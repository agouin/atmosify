//! Telling whether two stores mean the same song: `Bad Computer & Danyka Nadeau — Chasing
//! Clouds (Original Mix)` on one, `Bad Computer — Chasing Clouds (feat. Danyka Nadeau)` on another.

/// Lowercase, accents folded, punctuation as spaces, single-spaced.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        let c = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ī' => 'i',
            'ñ' | 'ń' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => 'o',
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => 'u',
            'ý' | 'ÿ' => 'y',
            'š' | 'ś' => 's',
            'ž' | 'ź' | 'ż' => 'z',
            'ł' => 'l',
            '&' => ' ',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        };
        out.push(c);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Brackets and suffixes that don't change the recording: featured artists, the default mix,
/// remasters. `(Extended Mix)`, `(VIP)`, remixes and edits stay: they are other recordings.
fn droppable(inner: &str) -> bool {
    let f = fold(inner);
    f.starts_with("feat ")
        || f.starts_with("ft ")
        || f.starts_with("featuring ")
        || f.starts_with("with ")
        || f == "original mix"
        || f == "original"
        || f == "explicit"
        || f == "clean"
        || f.contains("remaster")
}

/// A title for comparison: `Riddle (Original Mix)` and `Riddle [feat. X]` → `riddle`.
pub fn norm_title(t: &str) -> String {
    let mut s = String::new();
    let mut rest = t;
    // Remove droppable (…) and […] groups.
    while let Some(i) = rest.find(['(', '[']) {
        let close = if rest.as_bytes()[i] == b'(' { ')' } else { ']' };
        let Some(j) = rest[i..].find(close).map(|j| i + j) else { break };
        s.push_str(&rest[..i]);
        if !droppable(&rest[i + 1..j]) {
            s.push_str(&rest[i..=j]);
        }
        rest = &rest[j + 1..];
    }
    s.push_str(rest);
    // ` - Remastered 2011`, ` feat. X` without brackets.
    let mut f = fold(&s);
    for cut in [" feat ", " ft ", " featuring "] {
        if let Some(i) = f.find(cut) {
            f.truncate(i);
        }
    }
    if let Some(i) = f.find(" remaster") {
        f.truncate(i);
    }
    f.trim().to_string()
}

/// The credited artists, folded: `Bad Computer & Danyka Nadeau` → [bad computer, danyka nadeau].
pub fn artists(a: &str) -> Vec<String> {
    let mut f = format!(" {} ", a.to_lowercase());
    for sep in [" & ", ", ", " x ", " vs. ", " vs ", " feat. ", " feat ", " ft. ", " ft ", " featuring ", " with ", " and ", " + "] {
        f = f.replace(sep, "|");
    }
    f.split('|').map(fold).filter(|s| !s.is_empty()).collect()
}

/// Same song: equal titles (as compared) and at least one shared artist.
pub fn same_song(a_artist: &str, a_title: &str, b_artist: &str, b_title: &str) -> bool {
    if norm_title(a_title) != norm_title(b_title) {
        return false;
    }
    let (x, y) = (artists(a_artist), artists(b_artist));
    x.iter().any(|a| y.contains(a))
}

/// A grouping key: first artist + title.
pub fn key(artist: &str, title: &str) -> String {
    format!("{}|{}", artists(artist).into_iter().next().unwrap_or_default(), norm_title(title))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(norm_title("Riddle (Original Mix)"), "riddle");
        assert_eq!(norm_title("Paradigm (feat. Karra)"), "paradigm");
        assert_eq!(norm_title("Paradigm [feat. Karra]"), "paradigm");
        assert_eq!(norm_title("Paradigm feat. Karra"), "paradigm");
        assert_eq!(norm_title("Somewhere New - Remastered 2021"), "somewhere new");
        assert_eq!(norm_title("Riddle (Extended Mix)"), "riddle extended mix");
        assert_eq!(norm_title("Riddle (VIP)"), "riddle vip");
        assert_eq!(norm_title("4D"), "4d");
        assert_eq!(norm_title("Déjà Vu"), "deja vu");
    }

    #[test]
    fn songs_across_stores() {
        assert!(same_song("Bad Computer & Danyka Nadeau", "Chasing Clouds", "Bad Computer", "Chasing Clouds (Original Mix)"));
        assert!(same_song("Bad Computer", "Paradigm (feat. Karra)", "Bad Computer feat. Karra", "Paradigm"));
        assert!(same_song("Bad Computer, Ryan Coss", "4D", "Bad Computer & Ryan Coss", "4D"));
        assert!(!same_song("Bad Computer", "Riddle", "Bad Computer", "Riddle (Extended Mix)"));
        assert!(!same_song("Someone Else", "Riddle", "Bad Computer", "Riddle"));
        assert_eq!(key("Bad Computer & Ryan Coss", "4D"), "bad computer|4d");
    }
}
