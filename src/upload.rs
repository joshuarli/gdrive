//! Resumable binary create, expressed against a provider and a durable-receipt boundary.
//! Connect only to a provider bound to the intended account and trusted session origin.

use sha2::{Digest, Sha256};
use std::io::{self, Read, Seek, SeekFrom};

#[cfg(unix)]
pub mod disk;
pub mod google;

pub const CHUNK: usize = 256 * 1024;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    EmptyUnsupported,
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
    if !valid_intent(&intent) {
        return Err(Error::InvalidIntent);
    }
    let object = identity(source)?;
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

/// Prepare a stable-ID replacement: hash the source, then record a
/// receipt pinned to the existing object ID. No media is written yet.
pub fn prepare_update(
    store: &mut impl Checkpoint,
    intent: Intent,
    id: String,
    source: &mut (impl Read + Seek),
) -> Result<Receipt, Error> {
    if !valid_intent(&intent) || !valid_id(&id) {
        return Err(Error::InvalidIntent);
    }
    let object = identity(source)?;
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

/// Resume a stable-ID replacement: identical to `resume`, except the
/// session is opened with `begin_update` against the existing ID.
/// After the final chunk, `reconcile` verifies the object's new
/// identity; a pre-existing checkpoint with the same intent resumes.
pub fn resume_update(
    provider: &mut impl Provider,
    store: &mut impl Checkpoint,
    receipt: &mut Receipt,
    expected: &Intent,
    source: &mut (impl Read + Seek),
) -> Result<Verified, Error> {
    if &receipt.intent != expected {
        return Err(Error::InvalidIntent);
    }
    if identity(source)? != receipt.object {
        return Err(Error::ChangedSource);
    }
    if receipt.complete {
        return Err(Error::Unverified);
    }
    // No pre-send reconcile: the old content exists under this ID and
    // differs by definition. Reconcile only after media is sent.
    if let Some(session) = receipt.session.as_deref() {
        match provider.probe(session, receipt.object.bytes)? {
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            Ack::Pending(position) => {
                if position < receipt.committed || position > receipt.object.bytes {
                    return Err(Error::InvalidReply);
                }
                advance(store, receipt, position)?;
            }
            Ack::Expired => {
                // Drop the stale session and re-begin as an update.
                // Never reconcile here: the pre-existing object
                // differs from the receipt by definition.
                let mut next = receipt.clone();
                next.session = None;
                next.committed = 0;
                save(store, receipt, next)?;
            }
        }
    }
    if receipt.session.is_none() {
        let mut next = receipt.clone();
        let session = provider.begin_update(&receipt.intent, &receipt.id, receipt.object)?;
        if session.is_empty() {
            return Err(Error::InvalidReply);
        }
        next.session = Some(session);

        save(store, receipt, next)?;
    }
    if receipt.object.bytes == 0 {
        let session = receipt.session.as_deref().ok_or(Error::InvalidReply)?;
        match provider.probe(session, 0)? {
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            Ack::Pending(_) | Ack::Expired => return Err(Error::Retryable),
        }
    }
    let mut buffer = vec![0; CHUNK];
    while receipt.committed < receipt.object.bytes {
        let start = receipt.committed;
        let count = (receipt.object.bytes - start).min(CHUNK as u64) as usize;
        source.seek(SeekFrom::Start(start)).map_err(|_| Error::Io)?;
        source.read_exact(&mut buffer[..count]).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                Error::ChangedSource
            } else {
                Error::Io
            }
        })?;
        let session = receipt.session.as_deref().ok_or(Error::InvalidReply)?;
        match provider.send(session, start, receipt.object.bytes, &buffer[..count])? {
            Ack::Pending(end) => {
                if end < start || end > start + count as u64 {
                    return Err(Error::InvalidReply);
                }
                if end == start {
                    return Err(Error::Retryable);
                }
                advance(store, receipt, end)?;
            }
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            Ack::Expired => return Err(Error::Retryable),
        }
    }
    Err(Error::Unverified)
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
    if &receipt.intent != expected {
        return Err(Error::InvalidIntent);
    }
    if identity(source)? != receipt.object {
        return Err(Error::ChangedSource);
    }
    if let Some(result) = reconcile(provider, store, receipt)? {
        return Ok(result);
    }
    if receipt.complete {
        return Err(Error::Unverified);
    }

    if let Some(session) = receipt.session.as_deref() {
        match provider.probe(session, receipt.object.bytes)? {
            Ack::Complete => return reconcile(provider, store, receipt)?.ok_or(Error::Unverified),
            Ack::Pending(position) => {
                if position < receipt.committed || position > receipt.object.bytes {
                    return Err(Error::InvalidReply);
                }
                advance(store, receipt, position)?;
            }
            Ack::Expired => {
                if let Some(result) = reconcile(provider, store, receipt)? {
                    return Ok(result);
                }
                let mut next = receipt.clone();
                next.session = None;
                next.committed = 0;
                save(store, receipt, next)?;
            }
        }
    }

    if receipt.session.is_none() {
        let mut next = receipt.clone();
        let session = provider.begin(&receipt.intent, &receipt.id, receipt.object)?;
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
    while receipt.committed < receipt.object.bytes {
        let start = receipt.committed;
        let count = (receipt.object.bytes - start).min(CHUNK as u64) as usize;
        source.seek(SeekFrom::Start(start)).map_err(|_| Error::Io)?;
        source.read_exact(&mut buffer[..count]).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                Error::ChangedSource
            } else {
                Error::Io
            }
        })?;
        let session = receipt.session.as_deref().ok_or(Error::InvalidReply)?;
        match provider.send(session, start, receipt.object.bytes, &buffer[..count])? {
            Ack::Pending(end) => {
                if end < start || end > start + count as u64 {
                    return Err(Error::InvalidReply);
                }
                if end == start {
                    return Err(Error::Retryable);
                }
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

fn save(store: &mut impl Checkpoint, receipt: &mut Receipt, next: Receipt) -> Result<(), Error> {
    store.save(&next).map_err(|_| Error::Checkpoint)?;
    *receipt = next;
    Ok(())
}

/// Hash the source once for admission decisions; callers that need the
/// digest without starting a transfer use this instead of hashing twice.
pub fn identity(source: &mut (impl Read + Seek)) -> Result<Identity, Error> {
    source.seek(SeekFrom::Start(0)).map_err(|_| Error::Io)?;
    let mut buffer = [0; 64 * 1024];
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    loop {
        let n = source.read(&mut buffer).map_err(|_| Error::Io)?;
        if n == 0 {
            break;
        }
        bytes = bytes.checked_add(n as u64).ok_or(Error::Io)?;
        hash.update(&buffer[..n]);
    }
    Ok(Identity {
        bytes,
        sha256: hash.finalize().into(),
    })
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
        && !intent.name.is_empty()
        && !matches!(intent.name.as_str(), "." | "..")
        && !intent
            .name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
}
