//! Pure admission for one binary copy, independent of auth, transfer, or filesystem I/O.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Digest {
    Md5([u8; 16]),
    Sha256([u8; 32]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binary {
    pub bytes: u64,
    /// A provider digest or locally verified digest; never infer it from a tag.
    pub digest: Option<Digest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Missing,
    Binary(Binary),
    Ambiguous,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Create,
    SkipIdentical,
    Replace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    Ambiguous,
    Unsupported,
    Unverifiable,
    OverwriteRequired,
}

/// Admit a copy after the caller has resolved the exact destination under its configured root.
/// This does not execute a write or assert that the remote state is still unchanged.
pub fn admit(
    source: Binary,
    destination: Destination,
    overwrite: bool,
) -> Result<Admission, Conflict> {
    let target = match destination {
        Destination::Missing => {
            return source
                .digest
                .ok_or(Conflict::Unverifiable)
                .map(|_| Admission::Create);
        }
        Destination::Ambiguous => return Err(Conflict::Ambiguous),
        Destination::Unsupported => return Err(Conflict::Unsupported),
        Destination::Binary(target) => target,
    };
    let matches = match (source.digest, target.digest) {
        (Some(Digest::Md5(a)), Some(Digest::Md5(b))) => a == b,
        (Some(Digest::Sha256(a)), Some(Digest::Sha256(b))) => a == b,
        _ => return Err(Conflict::Unverifiable),
    };
    if source.bytes == target.bytes && matches {
        Ok(Admission::SkipIdentical)
    } else if overwrite {
        Ok(Admission::Replace)
    } else {
        Err(Conflict::OverwriteRequired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: Binary = Binary {
        bytes: 8,
        digest: Some(Digest::Sha256([3; 32])),
    };

    #[test]
    fn require_matching_bytes_and_digest_to_skip() {
        assert_eq!(
            admit(ORIGINAL, Destination::Missing, false),
            Ok(Admission::Create)
        );
        assert_eq!(
            admit(ORIGINAL, Destination::Binary(ORIGINAL), false),
            Ok(Admission::SkipIdentical)
        );
        let size_mismatch = Destination::Binary(Binary {
            bytes: 9,
            ..ORIGINAL
        });
        assert_eq!(
            admit(ORIGINAL, size_mismatch, false),
            Err(Conflict::OverwriteRequired)
        );
        assert_eq!(admit(ORIGINAL, size_mismatch, true), Ok(Admission::Replace));
        let digest_mismatch = Destination::Binary(Binary {
            digest: Some(Digest::Sha256([4; 32])),
            ..ORIGINAL
        });
        assert_eq!(
            admit(ORIGINAL, digest_mismatch, false),
            Err(Conflict::OverwriteRequired)
        );
    }

    #[test]
    fn refuse_ambiguous_unsupported_or_unverified_even_with_overwrite() {
        let unknown = Binary {
            digest: None,
            ..ORIGINAL
        };
        let other_algorithm = Binary {
            digest: Some(Digest::Md5([3; 16])),
            ..ORIGINAL
        };
        for (target, conflict) in [
            (Destination::Binary(unknown), Conflict::Unverifiable),
            (Destination::Binary(other_algorithm), Conflict::Unverifiable),
            (Destination::Ambiguous, Conflict::Ambiguous),
            (Destination::Unsupported, Conflict::Unsupported),
        ] {
            assert_eq!(admit(ORIGINAL, target, true), Err(conflict));
        }
        assert_eq!(
            admit(unknown, Destination::Missing, true),
            Err(Conflict::Unverifiable)
        );
    }
}
