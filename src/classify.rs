//! Pure logic: turning CNAME file content into a hostname, recognizing GitHub Pages targets, and deciding which
//! findings a CNAME file currently warrants. No I/O here, so it is all unit-tested.
use std::net::IpAddr;

use serde::Serialize;

/// The body GitHub Pages serves for a custom domain no repository has claimed.
pub const PAGES_UNCLAIMED_MARKER: &str = "There isn't a GitHub Pages site here";

/// Extract the hostname a CNAME file claims: first non-empty line, without scheme, path, port or trailing dot.
pub fn normalize_cname(content: &str) -> Result<String, String> {
    let line = content
        .lines()
        .map(|l| l.trim().trim_start_matches('\u{feff}'))
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| "empty file".to_string())?;
    let mut host = line;
    if let Some(i) = host.find("://") {
        host = &host[i + 3..];
    }
    host = host.split(['/', '?', '#', ' ', '\t']).next().unwrap_or("");
    if let Some(i) = host.rfind('@') {
        host = &host[i + 1..];
    }
    host = host.split(':').next().unwrap_or("");
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if is_valid_hostname(&host) {
        Ok(host)
    } else {
        Err(format!("not a hostname: {:.100}", line))
    }
}

fn is_valid_hostname(h: &str) -> bool {
    if h.len() > 253 || !h.contains('.') {
        return false;
    }
    h.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

/// `someuser.github.io` for a GitHub Pages CNAME target (also the legacy `*.github.com`), else None.
pub fn pages_target(name: &str) -> Option<String> {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    for suffix in [".github.io", ".github.com"] {
        if let Some(user) = n.strip_suffix(suffix)
            && !user.is_empty()
            && !user.contains('.')
            && user != "www"
            && user != "pages"
        {
            return Some(format!("{user}{suffix}"));
        }
    }
    None
}

/// The user/org part of a Pages target (`someuser` for `someuser.github.io`).
pub fn pages_user(target: &str) -> &str {
    target.split('.').next().unwrap_or(target)
}

/// GitHub Pages' published apex addresses (185.199.108-111.153 and 2606:50c0:8000-8003::153).
pub fn is_pages_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 185 && o[1] == 199 && (108..=111).contains(&o[2]) && o[3] == 153
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0x2606
                && s[1] == 0x50c0
                && (0x8000..=0x8003).contains(&s[2])
                && s[3..7] == [0, 0, 0, 0]
                && s[7] == 0x153
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Rcode {
    NoError,
    NxDomain,
    ServFail,
    Refused,
    Timeout,
    Error,
}

impl Rcode {
    pub fn as_str(self) -> &'static str {
        match self {
            Rcode::NoError => "NOERROR",
            Rcode::NxDomain => "NXDOMAIN",
            Rcode::ServFail => "SERVFAIL",
            Rcode::Refused => "REFUSED",
            Rcode::Timeout => "TIMEOUT",
            Rcode::Error => "ERROR",
        }
    }
    pub fn parse(s: &str) -> Rcode {
        match s {
            "NOERROR" => Rcode::NoError,
            "NXDOMAIN" => Rcode::NxDomain,
            "SERVFAIL" => Rcode::ServFail,
            "REFUSED" => Rcode::Refused,
            "TIMEOUT" => Rcode::Timeout,
            _ => Rcode::Error,
        }
    }
    /// A definite answer (as opposed to a transient failure that says nothing about the domain).
    pub fn is_definite(self) -> bool {
        matches!(self, Rcode::NoError | Rcode::NxDomain)
    }
}

/// What a DNS resolution of a domain found.
#[derive(Debug, Clone, PartialEq)]
pub struct Dns {
    pub rcode: Rcode,
    pub cname_chain: Vec<String>,
    /// rcode of the last name in the CNAME chain (NXDOMAIN there = dangling CNAME)
    pub final_rcode: Option<Rcode>,
    pub addrs: Vec<IpAddr>,
}

impl Dns {
    pub fn pages_target(&self) -> Option<String> {
        self.cname_chain.iter().find_map(|n| pages_target(n))
    }
    pub fn points_to_pages(&self) -> bool {
        self.pages_target().is_some() || self.addrs.iter().any(is_pages_ip)
    }
    /// Summary state for the domain list.
    pub fn state(&self) -> &'static str {
        match self.rcode {
            Rcode::NxDomain => "nxdomain",
            Rcode::NoError if self.final_rcode == Some(Rcode::NxDomain) => "dangling_cname",
            Rcode::NoError if self.points_to_pages() => "pages",
            Rcode::NoError if self.addrs.is_empty() && self.cname_chain.is_empty() => "no_records",
            Rcode::NoError => "external",
            _ => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// The domain's CNAME points at another user's Pages site than the repo that claims it (the old MISM).
    OwnerMismatch,
    /// The domain points at GitHub Pages but no repo serves it: anyone can claim it.
    TakeoverPossible,
    /// The domain (or the end of its CNAME chain) does not exist.
    DanglingDns,
}

impl FindingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FindingKind::OwnerMismatch => "owner_mismatch",
            FindingKind::TakeoverPossible => "takeover_possible",
            FindingKind::DanglingDns => "dangling_dns",
        }
    }
    pub const ALL: [FindingKind; 3] = [
        FindingKind::OwnerMismatch,
        FindingKind::TakeoverPossible,
        FindingKind::DanglingDns,
    ];
}

/// Everything known about one CNAME file, as input to [`classify`].
#[derive(Debug, Clone)]
pub struct Facts {
    pub repo_owner: String,
    pub repo_is_fork: bool,
    pub repo_deleted: bool,
    pub file_removed: bool,
    pub has_domain: bool,
    /// None = not checked yet
    pub author_logins: Option<Vec<String>>,
    /// None = not resolved yet
    pub dns: Option<Dns>,
    /// None = not checked (or the check failed)
    pub pages_404: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// The findings that should be open; every other open finding of the file is resolved with `reason`.
    pub open: Vec<(FindingKind, serde_json::Value)>,
    /// Kinds we cannot decide yet: their open findings are left alone.
    pub undecided: Vec<FindingKind>,
    /// Why findings that are no longer warranted are resolved.
    pub reason: &'static str,
    pub needs_repo_check: bool,
    pub needs_pages_check: bool,
}

pub fn classify(f: &Facts) -> Verdict {
    let mut v = Verdict {
        open: vec![],
        undecided: vec![],
        reason: "no longer applies",
        needs_repo_check: false,
        needs_pages_check: false,
    };
    if f.repo_deleted {
        v.reason = "repository deleted";
        return v;
    }
    if f.file_removed {
        v.reason = "CNAME file removed";
        return v;
    }
    if !f.has_domain {
        v.reason = "CNAME file no longer names a valid domain";
        return v;
    }
    let Some(dns) = &f.dns else {
        v.undecided = FindingKind::ALL.to_vec();
        return v;
    };
    if !dns.rcode.is_definite() {
        // a timeout or SERVFAIL says nothing about the domain: keep whatever we had
        v.undecided = FindingKind::ALL.to_vec();
        return v;
    }
    v.reason = "DNS no longer points to GitHub Pages";

    if dns.rcode == Rcode::NxDomain || dns.final_rcode == Some(Rcode::NxDomain) {
        let detail = serde_json::json!({
            "rcode": dns.rcode.as_str(),
            "cname_chain": dns.cname_chain,
        });
        v.open.push((FindingKind::DanglingDns, detail));
        return v;
    }

    if !dns.points_to_pages() {
        return v;
    }

    // owner mismatch: CNAME -> otheruser.github.io while the file lives in someone else's repo
    if let Some(target) = dns.pages_target() {
        let user = pages_user(&target).to_ascii_lowercase();
        if user != f.repo_owner.to_ascii_lowercase() && !f.repo_is_fork {
            match &f.author_logins {
                None => {
                    v.needs_repo_check = true;
                    v.undecided.push(FindingKind::OwnerMismatch);
                }
                Some(logins) if logins.iter().any(|l| l.eq_ignore_ascii_case(&user)) => {}
                Some(logins) => v.open.push((
                    FindingKind::OwnerMismatch,
                    serde_json::json!({
                        "pages_target": target,
                        "repo_owner": f.repo_owner,
                        "cname_authors": logins,
                    }),
                )),
            }
        }
    }

    match f.pages_404 {
        Some(true) => v.open.push((
            FindingKind::TakeoverPossible,
            serde_json::json!({
                "pages_target": dns.pages_target(),
                "addrs": dns.addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            }),
        )),
        Some(false) => {}
        None => {
            v.needs_pages_check = true;
            v.undecided.push(FindingKind::TakeoverPossible);
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn facts(dns: Option<Dns>) -> Facts {
        Facts {
            repo_owner: "Alice".into(),
            repo_is_fork: false,
            repo_deleted: false,
            file_removed: false,
            has_domain: true,
            author_logins: Some(vec!["alice".into()]),
            dns,
            pages_404: Some(false),
        }
    }

    fn cname(chain: &[&str], addrs: &[&str]) -> Dns {
        Dns {
            rcode: Rcode::NoError,
            cname_chain: chain.iter().map(|s| s.to_string()).collect(),
            final_rcode: Some(Rcode::NoError),
            addrs: addrs.iter().map(|a| ip(a)).collect(),
        }
    }

    fn kinds(v: &Verdict) -> Vec<FindingKind> {
        v.open.iter().map(|(k, _)| *k).collect()
    }

    #[test]
    fn normalize_plain_and_messy_content() {
        assert_eq!(normalize_cname("example.com\n").unwrap(), "example.com");
        assert_eq!(
            normalize_cname("  WWW.Example.COM.  ").unwrap(),
            "www.example.com"
        );
        assert_eq!(
            normalize_cname("https://docs.example.org/path?x=1").unwrap(),
            "docs.example.org"
        );
        assert_eq!(normalize_cname("\u{feff}example.io").unwrap(), "example.io");
        assert_eq!(normalize_cname("example.dev:443").unwrap(), "example.dev");
    }

    #[test]
    fn normalize_multi_line_takes_first_host() {
        // the old script fed the second line to dig and stored its error as the target
        assert_eq!(
            normalize_cname("www.aaronbenjamin.design\naaronbenjamin.design\n").unwrap(),
            "www.aaronbenjamin.design"
        );
        assert_eq!(
            normalize_cname("\n\n# comment\nfoo.example.com").unwrap(),
            "foo.example.com"
        );
    }

    #[test]
    fn normalize_rejects_garbage() {
        assert!(normalize_cname("").is_err());
        assert!(normalize_cname("   \n  ").is_err());
        assert!(normalize_cname("localhost").is_err());
        assert!(normalize_cname("not a domain at all!").is_err());
        assert!(normalize_cname("-bad-.example.com").is_err());
    }

    #[test]
    fn pages_targets() {
        assert_eq!(
            pages_target("open-wa.github.io.").as_deref(),
            Some("open-wa.github.io")
        );
        assert_eq!(
            pages_target("Charlie.GitHub.com.").as_deref(),
            Some("charlie.github.com")
        );
        assert_eq!(pages_target("github.io."), None);
        assert_eq!(pages_target("a.b.github.io"), None);
        assert_eq!(pages_target("opensourcefootball.netlify.app."), None);
        assert_eq!(pages_user("open-wa.github.io"), "open-wa");
    }

    #[test]
    fn pages_ips() {
        assert!(is_pages_ip(&ip("185.199.108.153")));
        assert!(is_pages_ip(&ip("185.199.111.153")));
        assert!(!is_pages_ip(&ip("185.199.112.153")));
        assert!(!is_pages_ip(&ip("185.199.108.154")));
        assert!(is_pages_ip(&ip("2606:50c0:8003::153")));
        assert!(!is_pages_ip(&ip("2606:50c0:8004::153")));
    }

    #[test]
    fn matching_owner_is_clean() {
        let v = classify(&facts(Some(cname(
            &["alice.github.io."],
            &["185.199.108.153"],
        ))));
        assert!(v.open.is_empty());
        assert!(v.undecided.is_empty());
    }

    #[test]
    fn other_users_pages_target_is_owner_mismatch() {
        let mut f = facts(Some(cname(&["doge2077.github.io."], &["185.199.108.153"])));
        f.repo_owner = "haueosc".into();
        f.author_logins = Some(vec!["haueosc".into()]);
        assert_eq!(kinds(&classify(&f)), vec![FindingKind::OwnerMismatch]);
    }

    #[test]
    fn mismatch_passes_for_forks_and_matching_committers() {
        let mut f = facts(Some(cname(&["bob.github.io."], &["185.199.108.153"])));
        f.repo_is_fork = true;
        assert!(classify(&f).open.is_empty());
        f.repo_is_fork = false;
        f.author_logins = Some(vec!["alice".into(), "Bob".into()]);
        assert!(classify(&f).open.is_empty());
    }

    #[test]
    fn mismatch_waits_for_repo_check() {
        let mut f = facts(Some(cname(&["bob.github.io."], &["185.199.108.153"])));
        f.author_logins = None;
        let v = classify(&f);
        assert!(v.open.is_empty());
        assert!(v.needs_repo_check);
        assert_eq!(v.undecided, vec![FindingKind::OwnerMismatch]);
    }

    #[test]
    fn apex_on_pages_ips_is_not_dead() {
        // the old script classified every apex domain as DEAD because it had no CNAME
        let f = facts(Some(cname(&[], &["185.199.108.153", "185.199.109.153"])));
        let v = classify(&f);
        assert!(v.open.is_empty());
        assert_eq!(f.dns.as_ref().unwrap().state(), "pages");
    }

    #[test]
    fn unclaimed_pages_is_takeover() {
        let mut f = facts(Some(cname(&[], &["185.199.108.153"])));
        f.pages_404 = Some(true);
        assert_eq!(kinds(&classify(&f)), vec![FindingKind::TakeoverPossible]);
        f.pages_404 = None;
        let v = classify(&f);
        assert!(v.needs_pages_check);
        assert_eq!(v.undecided, vec![FindingKind::TakeoverPossible]);
    }

    #[test]
    fn nxdomain_and_dangling_cname() {
        let mut d = cname(&[], &[]);
        d.rcode = Rcode::NxDomain;
        assert_eq!(d.state(), "nxdomain");
        assert_eq!(
            kinds(&classify(&facts(Some(d)))),
            vec![FindingKind::DanglingDns]
        );

        let mut d = cname(&["gone.herokuapp.com."], &[]);
        d.final_rcode = Some(Rcode::NxDomain);
        assert_eq!(d.state(), "dangling_cname");
        assert_eq!(
            kinds(&classify(&facts(Some(d)))),
            vec![FindingKind::DanglingDns]
        );
    }

    #[test]
    fn external_target_is_clean_and_resolves_findings() {
        let d = cname(&["opensourcefootball.netlify.app."], &["75.2.60.5"]);
        assert_eq!(d.state(), "external");
        let v = classify(&facts(Some(d)));
        assert!(v.open.is_empty());
        assert!(v.undecided.is_empty());
        assert_eq!(v.reason, "DNS no longer points to GitHub Pages");
    }

    #[test]
    fn timeout_keeps_everything_undecided() {
        let mut d = cname(&[], &[]);
        d.rcode = Rcode::Timeout;
        assert_eq!(d.state(), "error");
        let v = classify(&facts(Some(d)));
        assert!(v.open.is_empty());
        assert_eq!(v.undecided.len(), 3);
    }

    #[test]
    fn removal_resolves_everything() {
        let mut f = facts(Some(cname(&["bob.github.io."], &[])));
        f.file_removed = true;
        let v = classify(&f);
        assert!(v.open.is_empty() && v.undecided.is_empty());
        assert_eq!(v.reason, "CNAME file removed");
        f.repo_deleted = true;
        assert_eq!(classify(&f).reason, "repository deleted");
    }
}
