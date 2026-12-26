//! Recognizing the same repo on two machines, where it can be registered
//! under different names and paths, by its `origin` URL.

use crate::data::store::{Repo, Store};
use crate::error::{Error, Result};
use crate::git::snapshot::plumbing;
use std::path::Path;

/// `url` as `host/path`, the same for the scp-style, ssh and https forms.
/// User names and tokens are dropped. A local path stays a path. `None` for
/// what means nothing elsewhere, like a relative path.
pub fn normalize(url: &str) -> Option<String> {
    let url = url.trim();
    let tidy = |p: &str| {
        let p = p.trim_end_matches('/');
        p.strip_suffix(".git").unwrap_or(p).to_string()
    };
    if let Some(path) = url.strip_prefix("file://") {
        return path.starts_with('/').then(|| tidy(path));
    }
    if url.starts_with('/') {
        return Some(tidy(url));
    }
    let (authority, path, default_port) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            let port = match scheme {
                "ssh" | "git+ssh" => ":22",
                "https" => ":443",
                "http" => ":80",
                _ => "",
            };
            (authority, path, port)
        }
        None => {
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') {
                return None;
            }
            (authority, path, "")
        }
    };
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    let host = host.strip_suffix(default_port).unwrap_or(&host);
    let path = tidy(path.trim_start_matches('/'));
    (!host.is_empty() && !path.is_empty()).then(|| format!("{host}/{path}"))
}

/// The normalized `origin` of the repo at `path`, if it has a usable one.
pub async fn of(path: &Path) -> Option<String> {
    let url = plumbing(path, &["remote", "get-url", "origin"])
        .await
        .ok()?;
    normalize(&url)
}

/// The one registered repo whose origin is `origin`.
pub async fn find_repo(store: &Store, origin: &str) -> Result<Repo> {
    let mut found = Vec::new();
    let mut names = Vec::new();
    for repo in store.repos()? {
        names.push(repo.name.clone());
        if of(&repo.path).await.as_deref() == Some(origin) {
            found.push(repo);
        }
    }
    let machine = crate::mobile::host_name();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(Error::UserInput(format!(
            "no repo registered on {machine} has the origin {origin}; registered: {}",
            if names.is_empty() {
                "(none)".to_string()
            } else {
                names.join(", ")
            }
        ))),
        _ => {
            let names: Vec<_> = found.iter().map(|r| r.name.as_str()).collect();
            Err(Error::UserInput(format!(
                "several repos registered on {machine} have the origin {origin}, so wsx \
                 can't tell which one to sync: {}",
                names.join(", ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_forms_of_one_url_are_equal() {
        for url in [
            "git@github.com:me/repo.git",
            "github.com:me/repo",
            "ssh://git@github.com/me/repo.git",
            "ssh://git@GitHub.com:22/me/repo/",
            "https://github.com/me/repo",
            "https://user:token@github.com:443/me/repo.git\n",
            "git@github.com:/me/repo.git",
        ] {
            assert_eq!(
                normalize(url).as_deref(),
                Some("github.com/me/repo"),
                "{url}"
            );
        }
        assert_eq!(normalize("/srv/r.git"), normalize("file:///srv/r"));
    }

    #[test]
    fn different_repos_differ_and_local_ones_have_no_name() {
        assert_ne!(normalize("a.com:me/r"), normalize("b.com:me/r"));
        assert_ne!(normalize("a.com:me/r"), normalize("a.com:you/r"));
        assert_ne!(normalize("ssh://a.com:2222/r"), normalize("ssh://a.com/r"));
        for url in ["", "../r", "./a:b", "https://github.com/", "x:"] {
            assert_eq!(normalize(url), None, "{url}");
        }
    }

    #[tokio::test]
    async fn none_or_several_matching_repos_is_an_error_naming_them() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let add = |name: &str, url: &str| {
            let path = tmp.path().join(name);
            for args in [
                vec!["init", "-q", path.to_str().unwrap()],
                vec!["-C", path.to_str().unwrap(), "remote", "add", "origin", url],
            ] {
                let ok = std::process::Command::new("git").args(args).status();
                assert!(ok.unwrap().success());
            }
            store.add_repo(&path, name, "").unwrap();
        };
        add("other", "git@h:x/other.git");
        let e = find_repo(&store, "h/x/r").await.unwrap_err().to_string();
        assert!(e.contains("h/x/r") && e.contains("other"), "{e}");
        add("one", "git@h:x/r.git");
        assert_eq!(find_repo(&store, "h/x/r").await.unwrap().name, "one");
        add("two", "https://h/x/r");
        let e = find_repo(&store, "h/x/r").await.unwrap_err().to_string();
        assert!(e.contains("one, two") && !e.contains("other"), "{e}");
    }
}
