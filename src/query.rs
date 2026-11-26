use anyhow::{bail, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub owner: String,
    pub repo: String,
}

#[cfg(test)]
impl Target {
    pub fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
        }
    }
}

impl Target {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    #[allow(dead_code)]
    pub fn url(&self) -> String {
        format!("https://github.com/{}", self.full_name())
    }
}

/// Accepts every shape people actually paste:
///
/// ```text
/// owner/repo
/// owner repo
/// https://github.com/owner/repo
/// https://github.com/owner/repo.git
/// https://github.com/owner/repo/tree/main/src
/// git@github.com:owner/repo.git
/// ssh://git@github.com/owner/repo
/// github.com/owner/repo
/// repo                      (uses default_owner)
/// ```
pub fn parse(input: &str, default_owner: Option<&str>) -> Result<Target> {
    // git@github.com:owner/repo(.git)
    let mut s = input.trim();
    if s.is_empty() {
        bail!("empty target; try owner/repo or a GitHub URL");
    }
    if let Some(rest) = strip_prefix_ignore_case(s, "git@github.com:") {
        s = rest;
    } else if let Some(rest) = strip_prefix_ignore_case(s, "ssh://git@github.com/") {
        s = rest;
    } else {
        for scheme in ["https://", "http://"] {
            if let Some(rest) = strip_prefix_ignore_case(s, scheme) {
                s = rest;
                break;
            }
        }
        if let Some(rest) = strip_prefix_ignore_case(s, "www.") {
            s = rest;
        }
        // Only github.com URLs are meaningful; reject other hosts instead of
        // turning "gitlab.com/a/b" into owner "gitlab.com".
        if let Some((host, rest)) = s.split_once('/') {
            if host.contains('.') || host.eq_ignore_ascii_case("github.com") {
                if host.eq_ignore_ascii_case("github.com") {
                    s = rest;
                } else {
                    bail!("only github.com URLs are supported (got {host:?})");
                }
            }
        }
    }

    // Drop ?query and #fragment.
    s = s.split(['?', '#']).next().unwrap_or(s);
    s = s.trim_end_matches('/');

    let path = s.trim();
    let mut segments: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();

    // "owner repo" (space separated, no slash)
    if segments.len() == 1 && !path.contains('/') {
        let words: Vec<&str> = path.split_whitespace().collect();
        if words.len() == 2 {
            segments = words;
        }
    }

    let (owner, repo) = match segments.len() {
        0 => bail!("could not find a repo in {input:?}"),
        1 => {
            let repo = clean_repo(segments[0]);
            match default_owner {
                Some(owner) => (owner.to_string(), repo),
                None => bail!(
                    "{input:?} has no owner; use owner/repo, or pass --owner <login> for bare names"
                ),
            }
        }
        _ => (segments[0].to_string(), clean_repo(segments[1])),
    };

    if !is_valid_part(&owner) {
        bail!("invalid owner {owner:?} (from {input:?})");
    }
    if repo.is_empty() || !is_valid_part(&repo) {
        bail!("invalid repo name {repo:?} (from {input:?})");
    }
    Ok(Target { owner, repo })
}

fn clean_repo(repo: &str) -> String {
    let r = repo.split_whitespace().next().unwrap_or(repo);
    r.strip_suffix(".git").unwrap_or(r).to_string()
}

fn is_valid_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && s != "."
        && s != ".."
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_owner_repo() {
        let t = parse("fezjo/goldenfork", None).unwrap();
        assert_eq!(t, Target::new("fezjo", "goldenfork"));
    }

    #[test]
    fn space_separated() {
        let t = parse("fezjo goldenfork", None).unwrap();
        assert_eq!(t, Target::new("fezjo", "goldenfork"));
    }

    #[test]
    fn urls() {
        for input in [
            "https://github.com/fezjo/goldenfork",
            "https://github.com/fezjo/goldenfork/",
            "https://github.com/fezjo/goldenfork.git",
            "https://github.com/fezjo/goldenfork/tree/main/src",
            "http://www.github.com/fezjo/goldenfork?tab=readme",
            "github.com/fezjo/goldenfork",
            "git@github.com:fezjo/goldenfork.git",
            "ssh://git@github.com/fezjo/goldenfork",
            "  fezjo/goldenfork  ",
        ] {
            let t = parse(input, None).unwrap();
            assert_eq!(t, Target::new("fezjo", "goldenfork"), "{input}");
        }
    }

    #[test]
    fn bare_repo_needs_owner() {
        assert!(parse("goldenfork", None).is_err());
        let t = parse("goldenfork", Some("fezjo")).unwrap();
        assert_eq!(t, Target::new("fezjo", "goldenfork"));
    }

    #[test]
    fn rejects_junk() {
        assert!(parse("", None).is_err());
        assert!(parse("https://gitlab.com/a/b", None).is_err());
        assert!(parse("a/b/c/d", None).map(|t| t.full_name()).unwrap_or_default() == "a/b");
    }
}
