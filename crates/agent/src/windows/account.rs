//! Names of Windows accounts.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// For a local account the name of the computer.
    pub domain: String,
    pub user: String,
}

impl Account {
    /// The one that runs this program.
    pub fn current() -> Option<Self> {
        let get = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        Some(Self {
            domain: get("USERDOMAIN")?,
            user: get("USERNAME")?,
        })
    }

    pub fn is_same(&self, other: &Self) -> bool {
        let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
        same(&self.user, &other.user) && same(&self.domain, &other.domain)
    }
}

impl fmt::Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, r"{}\{}", self.domain, self.user)
    }
}

impl std::str::FromStr for Account {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.split_once('\\') {
            Some((domain, user)) if !domain.is_empty() && !user.is_empty() => Ok(Self {
                domain: domain.to_owned(),
                user: user.to_owned(),
            }),
            _ => Err(r"an account looks like COMPUTER\name. `whoami` shows yours"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_compared_as_windows_does() {
        let same = |a: &str, b: &str| {
            let parse = |text: &str| text.parse::<Account>().unwrap();
            parse(a).is_same(&parse(b))
        };
        assert!(same(r"PC\Me", r"pc\me"));
        assert!(!same(r"PC\me", r"PC\you"));
        assert!(!same(r"PC\me", r"CORP\me"));
        for bad in ["me", r"\me", r"PC\", ""] {
            assert!(bad.parse::<Account>().is_err(), "{bad:?}");
        }
    }
}
