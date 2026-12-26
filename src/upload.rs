//! Resumable binary create, expressed against a provider and a durable-receipt boundary.
//! Connect only to a provider bound to the intended account and trusted session origin.

use sha2::{Digest, Sha256};
use std::io::{self, Read, Seek, SeekFrom};

#[cfg(unix)]
pub mod disk;
pub mod google;

/// Resumable chunk size. Must stay a multiple of Google's 256 KiB
/// alignment requirement; 8 MiB keeps a 4 GiB upload at 512
/// requests and one checkpoint fsync per chunk instead of 16,384.
pub const CHUNK: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub scope: String,
    pub parent: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub id: String,
    pub intent: Intent,
    pub object: Identity,
}

#[derive(Clone)]
pub struct Receipt {
    intent: Intent,
    id: String,
    object: Identity,
    // An actual provider's opaque locator can be sensitive. Never Debug or print it.
    session: Option<String>,
    committed: u64,
    complete: bool,
}

impl Receipt {
    pub fn committed(&self) -> u64 {
        self.committed
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn object(&self) -> Identity {
        self.object
    }

    pub fn intent(&self) -> &Intent {
        &self.intent
    }

    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// Whether this unfinished receipt continues an upload of `object` to `intent`.
    pub fn continues(&self, intent: &Intent, object: Identity) -> bool {
        !self.complete && self.intent == *intent && self.object == object
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidIntent,
    AuthorizationRequired,
    /// Quota exhausted: fatal, not retryable. Mirrors rclone's
    /// `shouldRetry`, which treats `downloadQuotaExceeded`,
    /// `quotaExceeded`, `storageQuotaExceeded`, and
    /// `teamDriveFileLimitExceeded` as fatal (its StopOn*Limit).
    QuotaExceeded,
    ChangedSource,
    Conflict,
    InvalidReply,
    Unverified,
    Retryable,
    Checkpoint,
    Io,
}

#[derive(Clone, Copy, Debug)]
pub enum Ack {
    Pending(u64),
    Complete,
    Expired,
}

pub trait Provider {
    /// Return an ID preallocated for this explicit destination scope.
    fn generate_id(&mut self, intent: &Intent) -> Result<String, Error>;
    /// Must look up this exact ID independently of the session and not return
    /// an unverified object as a Verified value.
    fn lookup(&mut self, intent: &Intent, id: &str) -> Result<Option<Verified>, Error>;
    /// Open a resumable create using the supplied pre-generated ID; no overwrite.
    fn begin(&mut self, intent: &Intent, id: &str, object: Identity) -> Result<String, Error>;
    /// Open a resumable update session for an existing object ID.
    /// The default is unsupported; providers that support stable-ID
    /// replacement override it.
    fn begin_update(
        &mut self,
        intent: &Intent,
        id: &str,
        object: Identity,
    ) -> Result<String, Error> {
        let _ = (intent, id, object);
        Err(Error::InvalidIntent)
    }
    fn probe(&mut self, session: &str, total: u64) -> Result<Ack, Error>;
    /// A borrowed chunk so a provider need not allocate or buffer the whole file.
    fn send(&mut self, session: &str, start: u64, total: u64, bytes: &[u8]) -> Result<Ack, Error>;
}

pub trait Checkpoint {
    /// Atomically replace the previously committed record or return an error.
    /// An actual store must protect session contents and survive process failure.
    fn save(&mut self, receipt: &Receipt) -> io::Result<()>;
}

/// Compute the immutable snapshot identity and reserve an ID before any upload
/// or session exists. If saving fails, no media write or session start is made.
pub fn prepare(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    intent: Intent,
    source: &mut (impl Read + Seek),
) -> Result<Receipt, Error> {
    let object = identity(source)?;
    prepare_with(provider, store, intent, object)
}

/// Reserve an ID using a precomputed source identity. Callers that
/// already hashed the source for admission (the backend does) pass
/// the digest through instead of re-hashing the whole file.
pub fn prepare_with(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    intent: Intent,
    object: Identity,
) -> Result<Receipt, Error> {
    if !valid_intent(&intent) {
        return Err(Error::InvalidIntent);
    }
    let id = provider.generate_id(&intent)?;
    if !valid_id(&id) {
        return Err(Error::InvalidReply);
    }
    let receipt = Receipt {
        intent,
        id,
        object,
        session: None,
        committed: 0,
        complete: false,
    };
    store.save(&receipt).map_err(|_| Error::Checkpoint)?;
    Ok(receipt)
}

/// Record a stable-ID replacement receipt from a precomputed identity.
pub fn prepare_update_with(
    store: &mut impl Checkpoint,
    intent: Intent,
    id: String,
    object: Identity,
) -> Result<Receipt, Error> {
    if !valid_intent(&intent) || !valid_id(&id) {
        return Err(Error::InvalidIntent);
    }
    let receipt = Receipt {
        intent,
        id,
        object,
        session: None,
        committed: 0,
        complete: false,
    };
    store.save(&receipt).map_err(|_| Error::Checkpoint)?;
    Ok(receipt)
}

/// Resume a stable-ID replacement: same engine as `resume`, except the
/// session is opened with `begin_update` against the existing ID and
/// pre-send reconciliation is skipped (the old content exists under
/// this ID and differs by definition).
pub fn resume_update(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    receipt: &mut Receipt,
    expected: &Intent,
    source: &mut (impl Read + Seek),
) -> Result<Verified, Error> {
    drive(provider, store, receipt, expected, source, Mode::Update)
}

/// Continue from the actual provider's offset. A success requires the remote
/// exact-ID identity to be independently verified, not merely a final ACK.
pub fn resume(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    receipt: &mut Receipt,
    expected: &Intent,
    source: &mut (impl Read + Seek),
) -> Result<Verified, Error> {
    drive(provider, store, receipt, expected, source, Mode::Create)
}

/// Whether the receipt represents a fresh create or a stable-ID
/// replacement. This is the only difference between the two paths:
/// create reconciles before sending (a completed upload may already
/// exist after a lost ack); update never reconciles until media has
/// been sent (the pre-existing object differs by definition).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Create,
    Update,
}

fn drive(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    receipt: &mut Receipt,
    expected: &Intent,
    source: &mut (impl Read + Seek),
    mode: Mode,
) -> Result<Verified, Error> {
    if &receipt.intent != expected {
        return Err(Error::InvalidIntent);
    }
    if identity(source)? != receipt.object {
        return Err(Error::ChangedSource);
    }
    if mode == Mode::Create
        && let Some(result) = reconcile(provider, store, receipt)?
    {
        return Ok(result);
    }
    if receipt.complete {
        return Err(Error::Unverified);
    }
    if let Some(session) = receipt.session.as_deref() {
        match provider.probe(session, receipt.object.bytes)? {
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            // Fewer bytes than before is possible when Drive lost some. They
            // are sent again, and the hash of the whole object decides.
            Ack::Pending(position) => {
                if position > receipt.object.bytes {
                    return Err(Error::InvalidReply);
                }
                advance(store, receipt, position)?;
            }
            Ack::Expired => {
                if mode == Mode::Create
                    && let Some(result) = reconcile(provider, store, receipt)?
                {
                    return Ok(result);
                }
                restart(store, receipt)?;
            }
        }
    }
    if receipt.session.is_none() {
        let mut next = receipt.clone();
        let session = match mode {
            Mode::Create => provider.begin(&receipt.intent, &receipt.id, receipt.object)?,
            Mode::Update => provider.begin_update(&receipt.intent, &receipt.id, receipt.object)?,
        };
        if session.is_empty() {
            return Err(Error::InvalidReply);
        }
        next.session = Some(session);
        save(store, receipt, next)?;
    }
    // A zero-byte object finalizes on the first status query.
    if receipt.object.bytes == 0 {
        let session = receipt.session.as_deref().ok_or(Error::InvalidReply)?;
        match provider.probe(session, 0)? {
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            Ack::Pending(_) | Ack::Expired => return Err(Error::Retryable),
        }
    }
    let mut buffer = vec![0; CHUNK];
    // The source was hashed first and is read again here, so it may have
    // changed in between. The last chunk commits the object, over a good older
    // one when replacing, so send it only if the bytes add up to that hash.
    let mut sent = Sha256::new();
    source.seek(SeekFrom::Start(0)).map_err(|_| Error::Io)?;
    hash(&mut Read::take(&mut *source, receipt.committed), &mut sent)?;
    while receipt.committed < receipt.object.bytes {
        let start = receipt.committed;
        let count = (receipt.object.bytes - start).min(CHUNK as u64) as usize;
        source.seek(SeekFrom::Start(start)).map_err(|_| Error::Io)?;
        let changed = match source.read_exact(&mut buffer[..count]) {
            Ok(()) if start + count as u64 == receipt.object.bytes => {
                let mut whole = sent.clone();
                whole.update(&buffer[..count]);
                <[u8; 32]>::from(whole.finalize()) != receipt.object.sha256
            }
            Ok(()) => false,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => true,
            Err(_) => return Err(Error::Io),
        };
        if changed {
            restart(store, receipt)?;
            return Err(Error::ChangedSource);
        }
        let session = receipt.session.as_deref().ok_or(Error::InvalidReply)?;
        match provider.send(session, start, receipt.object.bytes, &buffer[..count])? {
            Ack::Pending(end) => {
                if end < start || end > start + count as u64 {
                    return Err(Error::InvalidReply);
                }
                if end == start {
                    return Err(Error::Retryable);
                }
                sent.update(&buffer[..(end - start) as usize]);
                advance(store, receipt, end)?;
            }
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            // Leave the session recorded until the next probe can reconcile it.
            Ack::Expired => return Err(Error::Retryable),
        }
    }
    Err(Error::Unverified)
}

fn reconcile(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    receipt: &mut Receipt,
) -> Result<Option<Verified>, Error> {
    let Some(remote) = provider.lookup(&receipt.intent, &receipt.id)? else {
        return Ok(None);
    };
    if remote.id != receipt.id || remote.intent != receipt.intent || remote.object != receipt.object
    {
        return Err(Error::Conflict);
    }
    if !receipt.complete {
        let mut next = receipt.clone();
        next.complete = true;
        next.committed = next.object.bytes;
        next.session = None;
        save(store, receipt, next)?;
    }
    Ok(Some(remote))
}

fn advance(store: &mut impl Checkpoint, receipt: &mut Receipt, end: u64) -> Result<(), Error> {
    if receipt.committed != end {
        let mut next = receipt.clone();
        next.committed = end;
        save(store, receipt, next)?;
    }
    Ok(())
}

/// Forget the session, so that the next attempt sends every byte again.
fn restart(store: &mut impl Checkpoint, receipt: &mut Receipt) -> Result<(), Error> {
    let mut next = receipt.clone();
    next.session = None;
    next.committed = 0;
    save(store, receipt, next)
}

fn save(store: &mut impl Checkpoint, receipt: &mut Receipt, next: Receipt) -> Result<(), Error> {
    store.save(&next).map_err(|_| Error::Checkpoint)?;
    *receipt = next;
    Ok(())
}

/// Hash the source once for admission decisions; callers that need the
/// digest without starting a transfer use this instead of hashing twice.
pub fn identity(source: &mut (impl Read + Seek)) -> Result<Identity, Error> {
    source.seek(SeekFrom::Start(0)).map_err(|_| Error::Io)?;
    let mut digest = Sha256::new();
    let bytes = hash(source, &mut digest)?;
    Ok(Identity {
        bytes,
        sha256: digest.finalize().into(),
    })
}

/// Add everything left in `source` to `digest` and return its length.
fn hash(source: &mut impl Read, digest: &mut Sha256) -> Result<u64, Error> {
    let mut buffer = [0; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        let n = source.read(&mut buffer).map_err(|_| Error::Io)?;
        if n == 0 {
            return Ok(bytes);
        }
        bytes = bytes.checked_add(n as u64).ok_or(Error::Io)?;
        digest.update(&buffer[..n]);
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn valid_intent(intent: &Intent) -> bool {
    !intent.scope.is_empty()
        && !intent.scope.chars().any(char::is_control)
        && valid_id(&intent.parent)
        && crate::uri::valid_segment(&intent.name)
}
