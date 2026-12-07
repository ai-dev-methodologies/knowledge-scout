//! robots.txt per RFC 9309.
//!
//! - Groups (§2.2.1): only the group(s) whose user-agent is our product token apply, matched case-insensitively
//!   and exactly (`knowledge-scout`, or `knowledge-scout/2.0`; never `knowledge` or `scout`). Groups for the same
//!   token are combined. Only when no group names us do the `*` groups apply; never both.
//! - Rules (§2.2.2): the longest matching rule (in octets) wins, Allow wins a tie, `*` and a final `$` work (§2.2.3).
//!   Rules and the request path are compared percent-normalised: non-ASCII is percent-encoded as UTF-8, an encoded
//!   unreserved character is decoded (`%7E` → `~`), and other escapes get upper-case hex (`%2f` → `%2F`).

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Robots {
    /// (allow, percent-normalised pattern)
    rules: Vec<(bool, String)>,
}

/// The product token of a User-Agent string: `knowledge-scout/0.3 (+…)` → `knowledge-scout`.
pub fn product_token(user_agent: &str) -> String {
    user_agent.trim().split(['/', ' ']).next().unwrap_or("").to_ascii_lowercase()
}

/// Percent-normalise a path or a rule (see the module comment). `*` and `$` pass through unchanged.
pub fn normalise(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = String::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                let v = h * 16 + l;
                if v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.' | b'_' | b'~') {
                    out.push(v as char);
                } else {
                    out.push_str(&format!("%{v:02X}"));
                }
                i += 3;
                continue;
            }
        }
        if c.is_ascii() {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
        i += 1;
    }
    out
}

impl Robots {
    pub fn allow_all() -> Robots {
        Robots::default()
    }

    pub fn parse(text: &str, token: &str) -> Robots {
        let token = token.to_ascii_lowercase();
        let (mut ours, mut star) = (vec![], vec![]);
        let mut named_us = false;
        // the current group: does it name us, does it name `*`, and have we seen a rule line (a User-agent line after
        // rules starts a new group)
        let (mut is_ours, mut is_star, mut in_rules) = (false, false, false);
        for raw in text.trim_start_matches('\u{feff}').lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once(':') else { continue };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            match k.as_str() {
                "user-agent" => {
                    if in_rules {
                        (is_ours, is_star, in_rules) = (false, false, false);
                    }
                    let agent = product_token(v);
                    if agent == "*" {
                        is_star = true;
                    } else if !token.is_empty() && agent == token {
                        is_ours = true;
                        named_us = true;
                    }
                }
                "allow" | "disallow" => {
                    in_rules = true;
                    // an empty Disallow means "nothing is disallowed"
                    if v.is_empty() {
                        continue;
                    }
                    let rule = (k == "allow", normalise(v));
                    if is_ours {
                        ours.push(rule.clone());
                    }
                    if is_star {
                        star.push(rule);
                    }
                }
                _ => {}
            }
        }
        Robots { rules: if named_us { ours } else { star } }
    }

    /// `path_and_query` as in the request line, e.g. `/a/b?x=1`.
    pub fn allowed(&self, path_and_query: &str) -> bool {
        let path = normalise(path_and_query);
        let mut best: Option<(usize, bool)> = None;
        for (allow, pat) in &self.rules {
            if matches(pat, &path) {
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
    fn only_the_most_specific_group_applies_and_star_is_the_fallback() {
        // RFC 9309 §2.2.1: our group alone; the `*` group's Allow does not let a banned bot in
        let txt = "User-agent: badbot\nDisallow: /\n\nUser-agent: knowledge-scout\nDisallow: /\n\nUser-agent: *\nAllow: /pub\nDisallow: /all\n";
        let r = Robots::parse(txt, "knowledge-scout");
        assert!(!r.allowed("/pub/x") && !r.allowed("/other"), "our group says Disallow: /");
        let r = Robots::parse(txt, "otherbot");
        assert!(r.allowed("/pub/x") && !r.allowed("/all/x") && r.allowed("/other"), "no group of its own: `*`");
        assert!(Robots::parse("User-agent: badbot\nDisallow: /\n", "ks").allowed("/x"), "no matching group, no `*`: no rules");
    }

    #[test]
    fn our_group_with_no_restrictions_still_replaces_star() {
        let r = Robots::parse("User-agent: *\nDisallow: /\n\nUser-agent: ks\nDisallow:\n", "ks");
        assert!(r.allowed("/x"));
    }

    #[test]
    fn the_product_token_matches_case_insensitively_and_exactly_never_as_a_substring() {
        let txt = "User-agent: scout\nUser-agent: knowledge\nAllow: /\n\nUser-agent: *\nDisallow: /\n";
        assert!(!Robots::parse(txt, "knowledge-scout").allowed("/x"), "`scout` and `knowledge` are other bots");
        let txt = "User-agent: Knowledge-Scout\nDisallow: /mine\n\nUser-agent: *\nDisallow: /\n";
        let r = Robots::parse(txt, "knowledge-scout");
        assert!(!r.allowed("/mine/a") && r.allowed("/other"), "case-insensitive");
        let r = Robots::parse("User-agent: knowledge-scout/2.0\nDisallow: /v\n\nUser-agent: *\nDisallow: /\n", "knowledge-scout");
        assert!(!r.allowed("/v") && r.allowed("/x"), "a version after the token is still the token");
        let r = Robots::parse("User-agent: knowledge-scout-pro\nAllow: /\n\nUser-agent: *\nDisallow: /\n", "knowledge-scout");
        assert!(!r.allowed("/x"), "a longer token is another bot");
    }

    #[test]
    fn groups_of_the_same_agent_are_combined_and_one_group_can_name_several_agents() {
        let txt = "User-agent: a\nUser-agent: ks\nDisallow: /one\n\nUser-agent: *\nDisallow: /star\n\nUser-agent: KS\nDisallow: /two\n";
        let r = Robots::parse(txt, "ks");
        assert!(!r.allowed("/one") && !r.allowed("/two") && r.allowed("/star"));
    }

    #[test]
    fn paths_and_rules_are_compared_percent_normalised() {
        let r = Robots::parse("User-agent: *\nDisallow: /~private\nDisallow: /café\nDisallow: /%7Euser\nDisallow: /a%2fb\n", "ks");
        for p in ["/%7Eprivate/x", "/%7eprivate/x", "/~private", "/caf%C3%A9/x", "/caf%c3%a9/x", "/~user/1", "/%7euser", "/a%2Fb"] {
            assert!(!r.allowed(p), "{p} is disallowed");
        }
        assert!(r.allowed("/a/b"), "an encoded reserved character (%2F) is not the character itself");
        assert!(r.allowed("/cafe"));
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
    fn empty_disallow_and_allow_all_allow_everything() {
        assert!(Robots::parse("User-agent: *\nDisallow:\n", "ks").allowed("/anything"));
        assert!(Robots::allow_all().allowed("/x"));
    }

    #[test]
    fn the_product_token_is_the_user_agent_before_the_version() {
        assert_eq!(product_token("Knowledge-Scout/0.3 (+https://x)"), "knowledge-scout");
    }
}
