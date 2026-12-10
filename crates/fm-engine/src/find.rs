//! Local find scoring (DESIGN 6.2 `mac_find`): every word of the query must
//! match a role word, the name, value, placeholder, help, identifier or the
//! nearest named ancestor. When nothing matches every word, a relaxed pass
//! (most words, or a one-letter typo) runs and is labelled as such. No model
//! call.

use crate::walk::RawNode;

/// One hit.
#[derive(Debug, Clone)]
pub(crate) struct Hit<'a, E> {
    pub node: &'a RawNode<E>,
    /// `sheet "Save As"`: the nearest named ancestor below the root.
    pub within: Option<String>,
    pub score: i64,
}

/// Hits, best first.
#[derive(Debug, Clone)]
pub(crate) struct Found<'a, E> {
    pub hits: Vec<Hit<'a, E>>,
    /// Matches in total before the limit.
    pub total: usize,
    /// No element matched every word; these match most of them.
    pub relaxed: bool,
}

/// The query's words, lower case, without surrounding punctuation.
pub(crate) fn words(q: &str) -> Vec<String> {
    q.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

struct Fields {
    name: String,
    role: String,
    value: String,
    extra: String,
    ancestor: String,
}

fn fields<E: Clone>(n: &RawNode<E>, ancestor: &str) -> Fields {
    let mut role = n.role();
    role.push(' ');
    role.push_str(&n.ax_role.trim_start_matches("AX").to_lowercase());
    if let Some(s) = &n.subrole {
        role.push(' ');
        role.push_str(&s.trim_start_matches("AX").to_lowercase());
    }
    let extra = [
        &n.placeholder,
        &n.help,
        &n.identifier,
        &n.desc,
        &n.title_el_value,
    ]
    .iter()
    .filter_map(|x| x.as_deref())
    .collect::<Vec<_>>()
    .join(" ");
    Fields {
        name: n.name().to_lowercase(),
        role: role.to_lowercase(),
        value: n.value_text().unwrap_or_default().to_lowercase(),
        extra: extra.to_lowercase(),
        ancestor: ancestor.to_lowercase(),
    }
}

/// The weight of the best field a word matches, or 0. A number matches
/// only a whole token: "2" finds "Task 2", not "Task 12" or "Task 3" with
/// the identifier `row2`.
fn word_score(w: &str, f: &Fields) -> i64 {
    let whole = |s: &str| s.split(|c: char| !c.is_alphanumeric()).any(|t| t == w);
    let number = w.chars().all(|c| c.is_ascii_digit());
    let has = |s: &str| if number { whole(s) } else { s.contains(w) };
    if whole(&f.name) {
        6
    } else if has(&f.name) {
        4
    } else if f.role.contains(w) {
        3
    } else if has(&f.value) || has(&f.extra) {
        2
    } else if has(&f.ancestor) {
        1
    } else {
        0
    }
}

/// Levenshtein distance up to 1 between `w` and some token of the fields.
fn near_miss(w: &str, f: &Fields) -> bool {
    if w.chars().count() < 4 {
        return false;
    }
    [&f.name, &f.role, &f.value, &f.extra].iter().any(|s| {
        s.split(|c: char| !c.is_alphanumeric())
            .any(|t| within_one(w, t))
    })
}

fn within_one(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 1 || a.len() < 3 || b.len() < 3 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Greater => i += 1,
            std::cmp::Ordering::Less => j += 1,
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

/// A role filter in one comparable form: lower case, no `AX` prefix, no
/// spaces, dashes or underscores (`AXButton`, `pop up button` and
/// `PopUp_Button` all become `button` or `popupbutton`).
fn compact_role(s: &str) -> String {
    let s = s.trim();
    let s = s
        .strip_prefix("AX")
        .or_else(|| s.strip_prefix("ax"))
        .filter(|r| !r.is_empty())
        .unwrap_or(s);
    s.chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether a role filter names this element's role: the rendered role word
/// or the AX role, or the start of one (`radio` for radio button, `popup`
/// for pop up button, `check` for checkbox).
pub(crate) fn role_matches(filter: &str, rendered: &str, ax_role: &str) -> bool {
    let f = compact_role(filter);
    if f.is_empty() {
        return true;
    }
    [compact_role(rendered), compact_role(ax_role)]
        .iter()
        .any(|r| r.starts_with(&f))
}

/// Searches the subtree below `root` (the root itself is not a hit).
pub(crate) fn search<'a, E: Clone>(
    root: &'a RawNode<E>,
    query: &str,
    role_filter: Option<&str>,
    limit: usize,
) -> Found<'a, E> {
    let ws = words(query);
    let role_filter = role_filter
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());
    let mut strict: Vec<Hit<'a, E>> = Vec::new();
    let mut loose: Vec<(usize, Hit<'a, E>)> = Vec::new();
    let whole_query = ws.join(" ");
    root.visit(&mut |n, chain| {
        if chain.is_empty() {
            return;
        }
        if let Some(r) = &role_filter
            && !role_matches(r, &n.role(), &n.ax_role)
        {
            return;
        }
        let within = chain
            .iter()
            .skip(1)
            .rev()
            .find(|a| !a.name().is_empty())
            .map(|a| format!("{} {}", a.role(), crate::roles::quoted(&a.name(), 60)));
        let f = fields(n, within.as_deref().unwrap_or(""));
        let mut score = 0;
        let mut matched = 0;
        for w in &ws {
            let s = word_score(w, &f);
            if s > 0 {
                matched += 1;
                score += s;
            } else if near_miss(w, &f) {
                score += 1;
            }
        }
        let bonus = {
            let mut b = 0;
            if !f.name.is_empty() && f.name == whole_query {
                b += 5;
            }
            if crate::roles::has_meaningful_action(&n.actions)
                || crate::roles::is_control_role(&n.ax_role)
            {
                b += 1;
            }
            if n.enabled == Some(false) {
                b -= 1;
            }
            b
        };
        let hit = Hit {
            node: n,
            within,
            score: score + bonus,
        };
        if ws.is_empty() {
            if role_filter.is_some() {
                strict.push(hit);
            }
        } else if matched == ws.len() {
            strict.push(hit);
        } else if score > 0 {
            loose.push((matched, hit));
        }
    });
    let relaxed = strict.is_empty() && !loose.is_empty();
    let mut hits: Vec<Hit<'a, E>> = if relaxed {
        let best = loose.iter().map(|(m, _)| *m).max().unwrap_or(0);
        loose
            .into_iter()
            .filter(|(m, h)| *m == best || h.score >= 3)
            .map(|(_, h)| h)
            .collect()
    } else {
        strict
    };
    hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    let total = hits.len();
    hits.truncate(limit);
    Found {
        hits,
        total,
        relaxed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_filters_accept_the_usual_spellings() {
        assert!(role_matches("AXButton", "button", "AXButton"));
        assert!(role_matches("button", "button", "AXButton"));
        assert!(role_matches("radio", "radio button", "AXRadioButton"));
        assert!(role_matches("popup", "pop up button", "AXPopUpButton"));
        assert!(role_matches(
            "Pop Up Button",
            "pop up button",
            "AXPopUpButton"
        ));
        assert!(role_matches("check", "checkbox", "AXCheckBox"));
        assert!(!role_matches("button", "radio button", "AXRadioButton"));
        assert!(!role_matches("slider", "button", "AXButton"));
    }

    #[test]
    fn query_words() {
        assert_eq!(words(" Save  \"button\"! "), vec!["save", "button"]);
    }

    #[test]
    fn a_number_matches_only_a_whole_token() {
        let f = |name: &str, extra: &str| Fields {
            name: name.into(),
            role: "row".into(),
            value: String::new(),
            extra: extra.into(),
            ancestor: String::new(),
        };
        assert_eq!(word_score("2", &f("task 2", "list.live.row1")), 6);
        assert_eq!(word_score("2", &f("task 3", "list.live.row2")), 0);
        assert_eq!(word_score("2", &f("task 12", "")), 0);
        assert_eq!(word_score("40", &f("total $40.00", "")), 6);
        // Words still match inside a name.
        assert_eq!(word_score("task", &f("tasks", "")), 4);
    }

    #[test]
    fn one_edit_apart() {
        assert!(within_one("buton", "button"));
        assert!(within_one("save", "sace"));
        assert!(!within_one("save", "open"));
        assert!(!within_one("ab", "abc"));
    }
}
