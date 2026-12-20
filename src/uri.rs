use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UriError {
    Scheme,
    Root,
    Segment,
    Encoding,
}

impl fmt::Display for UriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scheme => "expected a drive:// URI",
            Self::Root => "invalid Drive root alias",
            Self::Segment => "empty, relative, or unsupported Drive path segment",
            Self::Encoding => "invalid percent escape or non-UTF-8 Drive segment",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveUri {
    root: String,
    path: Vec<String>,
    directory: bool,
}

pub fn valid_alias(text: &str) -> bool {
    let Some(first) = text.bytes().next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl DriveUri {
    pub fn parse(text: &str) -> Result<Self, UriError> {
        let body = text.strip_prefix("drive://").ok_or(UriError::Scheme)?;
        let (root, tail) = body.split_once('/').unwrap_or((body, ""));
        if !valid_alias(root) {
            return Err(UriError::Root);
        }
        let directory = tail.is_empty() || tail.ends_with('/');
        let path = if tail.is_empty() {
            Vec::new()
        } else {
            tail.strip_suffix('/')
                .unwrap_or(tail)
                .split('/')
                .map(segment)
                .collect::<Result<_, _>>()?
        };
        Ok(Self {
            root: root.to_owned(),
            path,
            directory,
        })
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    pub fn path(&self) -> &[String] {
        &self.path
    }

    /// A root or trailing slash denotes the directory operand form.
    pub fn is_directory(&self) -> bool {
        self.directory
    }

    /// Last path segment, or `None` for a bare root.
    pub fn file_name(&self) -> Option<&str> {
        self.path.last().map(String::as_str)
    }

    /// Drop the last segment. A directory operand keeps its trailing
    /// slash meaning; the parent of `drive://a/b/` is `drive://a/`.
    pub fn parent(&self) -> Self {
        let mut parent = self.clone();
        parent.path.pop();
        parent.directory = true;
        parent
    }

    /// Drop the last segment, keeping the current directory flag.
    pub fn pop(&mut self) -> Option<String> {
        self.path.pop()
    }

    /// Append a segment, keeping the current directory flag.
    pub fn push(&mut self, segment: String) {
        self.path.push(segment);
    }

    /// Mark this URI as a directory operand (trailing-slash form).
    pub fn mark_directory(&mut self) {
        self.directory = true;
    }

    /// Mark this URI as an exact (file) operand.
    pub fn mark_exact(&mut self) {
        self.directory = false;
    }
}

impl fmt::Display for DriveUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "drive://{}/", self.root)?;
        for (i, name) in self.path.iter().enumerate() {
            if i != 0 {
                f.write_str("/")?;
            }
            for b in name.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    write!(f, "{}", char::from(b))?;
                } else {
                    write!(f, "%{b:02X}")?;
                }
            }
        }
        if self.directory && !self.path.is_empty() {
            f.write_str("/")?;
        }
        Ok(())
    }
}

fn segment(text: &str) -> Result<String, UriError> {
    if text.contains(['?', '#']) {
        return Err(UriError::Segment);
    }
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = hex(bytes.next()).ok_or(UriError::Encoding)?;
            let lo = hex(bytes.next()).ok_or(UriError::Encoding)?;
            decoded.push(hi * 16 + lo);
        } else {
            decoded.push(b);
        }
    }
    let name = String::from_utf8(decoded).map_err(|_| UriError::Encoding)?;
    if name.is_empty()
        || name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    {
        return Err(UriError::Segment);
    }
    Ok(name)
}

fn hex(byte: Option<u8>) -> Option<u8> {
    byte.map(char::from)?.to_digit(16).map(|n| n as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_round_trip_once_without_case_or_unicode_folding() {
        let raw = "drive://Archives/launch%20notes/é%3f%23+%252F/";
        let parsed = DriveUri::parse(raw).unwrap();
        assert_eq!(parsed.root(), "Archives");
        assert_eq!(parsed.path(), ["launch notes", "é?#+%2F"]);
        assert_eq!(
            parsed.to_string(),
            "drive://Archives/launch%20notes/%C3%A9%3F%23%2B%252F/"
        );
        assert_eq!(DriveUri::parse(&parsed.to_string()), Ok(parsed));
        assert_ne!(
            DriveUri::parse("drive://a/%C3%A9"),
            DriveUri::parse("drive://a/e%CC%81")
        );
    }

    #[test]
    fn syntax_distinguishes_root_directory_and_file() {
        for text in ["drive://archive", "drive://archive/", "drive://archive/a/"] {
            assert!(DriveUri::parse(text).unwrap().is_directory());
        }
        assert!(!DriveUri::parse("drive://archive/a").unwrap().is_directory());
    }

    #[test]
    fn reject_ambiguity_and_escape_tricks() {
        for text in [
            "s3://archive/a",
            "drive:///a",
            "drive://user@a/x",
            "drive://../x",
            "drive://a//",
            "drive://a/x//",
            "drive://a/x//y",
            "drive://a/x/..",
            "drive://a/%2e%2E",
            "drive://a/%00",
            "drive://a/%2f",
            "drive://a/%5c",
            "drive://a/%7f",
            "drive://a/%FF",
            "drive://a/%2",
            "drive://a/%ZZ",
            "drive://a/a?b",
            "drive://a/a#b",
        ] {
            assert!(DriveUri::parse(text).is_err(), "{text}");
        }
    }
}
