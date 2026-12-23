//! The version of the stack an archive was made by.

use std::fmt;
use std::str::FromStr;

/// `<COSMIC>.<COSMIC>.<WMDE>`, ordered by its numbers: `1.12.10` is newer than `1.12.9`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Version([u32; 3]);

impl Version {
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self([major, minor, patch])
    }
}

/// The text is not three numbers separated by dots.
#[derive(Debug, Eq, PartialEq)]
pub struct NotAVersion;

impl FromStr for Version {
    type Err = NotAVersion;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = text.split('.');
        let mut numbers = [0; 3];
        for number in &mut numbers {
            let part = parts.next().ok_or(NotAVersion)?;
            // `parse` takes a leading plus.
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(NotAVersion);
            }
            *number = part.parse().map_err(|_| NotAVersion)?;
        }
        if parts.next().is_some() {
            return Err(NotAVersion);
        }
        Ok(Self(numbers))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        text.parse().unwrap()
    }

    #[test]
    fn versions_are_ordered_by_numbers() {
        assert!(version("1.12.10") > version("1.12.9"));
        assert!(version("1.12.9") < version("1.12.10"));
        // COSMIC moves on and the number of WMDE does not start over.
        assert!(version("1.13.4") > version("1.12.10"));
        assert!(version("2.0.0") > version("1.99.99"));
        assert_eq!(version("1.12.4"), Version::new(1, 12, 4));
    }

    #[test]
    fn only_three_numbers_are_a_version() {
        for text in [
            "",
            "1",
            "1.12",
            "1.12.",
            "1.12.4.5",
            "1.12.4-dev",
            "1.12.+4",
            "1.12. 4",
            "1.12.99999999999",
            "a.b.c",
        ] {
            assert_eq!(text.parse::<Version>(), Err(NotAVersion), "{text:?}");
        }
    }

    #[test]
    fn a_version_reads_back_what_it_writes() {
        assert_eq!(version("1.12.10").to_string(), "1.12.10");
    }
}
