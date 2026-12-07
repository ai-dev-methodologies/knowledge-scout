//! robots.txt: the rules of the groups for `*` and for our own user-agent token, combined (a path is refused when the
//! longest matching rule among both is a Disallow; Allow wins a tie).

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Robots {
    /// (allow, pattern)
    rules: Vec<(bool, String)>,
    /// Everything is refused (the file could not be read: a server error).
    deny_all: bool,
}

/// The product token of a User-Agent string: `knowledge-scout/0.3 (+…)` → `knowledge-scout`.
pub fn product_token(user_agent: &str) -> String {
    user_agent.split(['/', ' ']).next().unwrap_or("").to_ascii_lowercase()
}

impl Robots {
    pub fn allow_all() -> Robots {
        Robots::default()
    }
    pub fn deny_all() -> Robots {
        Robots { rules: vec![], deny_all: true }
    }

    pub fn parse(text: &str, token: &str) -> Robots {
        let token = token.to_ascii_lowercase();
        let mut rules = vec![];
        // the current group: its agents, and whether we have seen a rule line (a new User-agent after rules starts a group)
        let mut agents: Vec<String> = vec![];
        let mut in_rules = false;
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once(':') else { continue };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            match k.as_str() {
                "user-agent" => {
                    if in_rules {
                        agents.clear();
                        in_rules = false;
                    }
                    agents.push(v.to_ascii_lowercase());
                }
                "allow" | "disallow" => {
                    in_rules = true;
                    let ours = agents.iter().any(|a| a == "*" || (!token.is_empty() && (a == &token || token.contains(a.as_str()) && !a.is_empty())));
                    // an empty Disallow means "nothing is disallowed"
                    if ours && !v.is_empty() {
                        rules.push((k == "allow", v.to_string()));
                    }
                }
                _ => {}
            }
        }
        Robots { rules, deny_all: false }
    }

    /// `path_and_query` as in the request line, e.g. `/a/b?x=1`.
    pub fn allowed(&self, path_and_query: &str) -> bool {
        if self.deny_all {
            return false;
        }
        let mut best: Option<(usize, bool)> = None;
        for (allow, pat) in &self.rules {
            if matches(pat, path_and_query) {
                let len = pat.len();
                best = match best {
                    Some((l, a)) if l > len || (l == len && a) => Some((l, a)),
                    _ => Some((len, *allow)),
                };
            }
        }
        best.is_none_or(|(_, allow)| allow)
    }
}

/// A prefix match where `*` matches any run of characters and a final `$` anchors the end.
fn matches(pat: &str, path: &str) -> bool {
    let (pat, anchored) = match pat.strip_suffix('$') {
        Some(p) => (p, true),
        None => (pat, false),
    };
    let parts: Vec<&str> = pat.split('*').collect();
    let mut rest = path;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 && anchored {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(at) => rest = &rest[at + part.len()..],
                None => return false,
            }
        }
    }
    !anchored || rest.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disallow_prefixes_for_star_apply() {
        let r = Robots::parse("User-agent: *\nDisallow: /private\nDisallow: /tmp/ # comment\n", "knowledge-scout");
        assert!(!r.allowed("/private"));
        assert!(!r.allowed("/private/a?x=1"));
        assert!(!r.allowed("/privatex"), "a prefix, not a path segment");
        assert!(!r.allowed("/tmp/a"));
        assert!(r.allowed("/public"));
        assert!(r.allowed("/tmp"));
    }

    #[test]
    fn our_own_group_and_star_both_apply_and_other_agents_do_not() {
        let txt = "User-agent: badbot\nDisallow: /\n\nUser-agent: knowledge-scout\nDisallow: /ours\n\nUser-agent: *\nDisallow: /all\n";
        let r = Robots::parse(txt, "knowledge-scout");
        assert!(!r.allowed("/ours/x") && !r.allowed("/all/x"));
        assert!(r.allowed("/other"), "the badbot group is not ours");
    }

    #[test]
    fn longest_match_wins_and_allow_wins_a_tie() {
        let r = Robots::parse("User-agent: *\nDisallow: /docs\nAllow: /docs/public\nDisallow: /x\nAllow: /x\n", "ks");
        assert!(!r.allowed("/docs/secret"));
        assert!(r.allowed("/docs/public/a"));
        assert!(r.allowed("/x"));
    }

    #[test]
    fn wildcards_and_end_anchors() {
        let r = Robots::parse("User-agent: *\nDisallow: /*.pdf$\nDisallow: /a*/b\n", "ks");
        assert!(!r.allowed("/files/x.pdf"));
        assert!(r.allowed("/files/x.pdf?dl=1"));
        assert!(!r.allowed("/ax/y/b"));
        assert!(r.allowed("/a"));
    }

    #[test]
    fn empty_disallow_allows_everything_and_deny_all_refuses_everything() {
        assert!(Robots::parse("User-agent: *\nDisallow:\n", "ks").allowed("/anything"));
        assert!(Robots::allow_all().allowed("/x"));
        assert!(!Robots::deny_all().allowed("/x"));
    }

    #[test]
    fn the_product_token_is_the_user_agent_before_the_version() {
        assert_eq!(product_token("Knowledge-Scout/0.3 (+https://x)"), "knowledge-scout");
    }
}
