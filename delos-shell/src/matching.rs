//! How a typed query picks tiles, and how the selection moves over them.

/// Tiles per row, per section: windows, apps, actions.
pub const COLUMNS: [usize; 3] = [4, 9, 9];

/// How well one typed word fits `text`, both lower case; 0 is no fit.
fn word_score(word: &str, text: &str) -> f64 {
    let letters: Vec<char> = text.chars().collect();
    let typed: Vec<char> = word.chars().collect();
    if let Some(at) = text.find(word) {
        let at = text[..at].chars().count();
        return if at == 0 {
            100.0
        } else if letters[at - 1].is_alphanumeric() {
            60.0
        } else {
            80.0
        };
    }
    let score = in_order(&typed, &letters);
    if score > 0.0 || typed.len() < 5 {
        return score;
    }
    // A slip of the finger: one letter too many ("overwattch") or two swapped
    // ("ovrewatch"). It fits once one of its letters is left out, for less.
    let without = |n: usize| [&typed[..n], &typed[n + 1..]].concat();
    (0..typed.len()).map(|n| in_order(&without(n), &letters)).fold(0.0, f64::max).div_euclid(2.0)
}

/// The letters of `typed` in order in `letters`, close together ("ffx" for firefox); 0 is no fit.
fn in_order(typed: &[char], letters: &[char]) -> f64 {
    let (mut position, mut first) = (0, None);
    for letter in typed {
        match letters[position..].iter().position(|found| found == letter) {
            Some(offset) => {
                position += offset;
                first.get_or_insert(position);
                position += 1;
            }
            None => return 0.0,
        }
    }
    let spread = position - first.unwrap_or(0);
    if typed.len() < 2 || spread > 2 * typed.len() + 2 {
        return 0.0;
    }
    40.0 - (spread - typed.len()) as f64 * 3.0
}

/// How well a typed query fits an item; 0 means it is not a match.
///
/// Every word of the query has to fit the name, or the extra text (keywords,
/// description) at half the worth. A short name beats a long one.
pub fn match_score(query: &str, name: &str, extra: &str) -> f64 {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.is_empty() {
        return 1.0;
    }
    let (name, extra) = (name.to_lowercase(), extra.to_lowercase());
    let mut total = 0.0;
    for word in &words {
        let best = word_score(word, &name).max(if extra.contains(word) { 30.0 } else { 0.0 });
        if best == 0.0 {
            return 0.0;
        }
        total += best;
    }
    total / words.len() as f64 - name.chars().count().min(100) as f64 * 0.05
}

/// Where the selection goes for a key.
///
/// `counts` is the number of tiles showing in each section, `at` is
/// (section, tile). "next" and "prev" walk every tile in reading order; "up"
/// and "down" move by rows and cross from one section to the next.
pub fn step(counts: [usize; 3], at: (usize, usize), key: &str) -> (usize, usize) {
    let live: Vec<usize> = (0..3).filter(|section| counts[*section] > 0).collect();
    if live.is_empty() {
        return at;
    }
    let (section, tile) = at;
    if !live.contains(&section) {
        return (live[0], 0);
    }
    let tile = tile.min(counts[section] - 1);
    let order: Vec<(usize, usize)> = live.iter().flat_map(|s| (0..counts[*s]).map(move |t| (*s, t))).collect();
    let here = order.iter().position(|place| *place == (section, tile)).unwrap_or(0);
    match key {
        "next" | "right" => return order[(here + 1) % order.len()],
        "prev" | "left" => return order[(here + order.len() - 1) % order.len()],
        _ => {}
    }
    let columns = COLUMNS[section];
    let (row, column) = (tile / columns, tile % columns);
    let place = live.iter().position(|s| *s == section).unwrap_or(0);
    match key {
        "down" => {
            if (row + 1) * columns < counts[section] {
                (section, (tile + columns).min(counts[section] - 1))
            } else if place + 1 == live.len() {
                (section, tile)
            } else {
                let below = live[place + 1];
                (below, (column * COLUMNS[below] / columns).min(counts[below] - 1))
            }
        }
        "up" => {
            if row > 0 {
                (section, tile - columns)
            } else if place == 0 {
                (section, tile)
            } else {
                let above = live[place - 1];
                let last_row = (counts[above] - 1) / COLUMNS[above] * COLUMNS[above];
                (above, (last_row + column * COLUMNS[above] / columns).min(counts[above] - 1))
            }
        }
        _ => (section, tile),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_a_query() {
        assert_eq!(match_score("", "Firefox", ""), 1.0);
        assert_eq!(match_score("fire", "Firefox", ""), 100.0 - 7.0 * 0.05);
        assert_eq!(match_score("fox", "Firefox", ""), 60.0 - 7.0 * 0.05);
        assert_eq!(match_score("code", "Visual Studio Code", ""), 80.0 - 18.0 * 0.05);
        assert_eq!(match_score("ffx", "Firefox", ""), 40.0 - 4.0 * 3.0 - 7.0 * 0.05);
        assert_eq!(match_score("browser", "Firefox", "web browser"), 30.0 - 7.0 * 0.05);
        assert_eq!(match_score("zzz", "Firefox", "web browser"), 0.0);
        // one letter too many, two swapped, and a word too short for that
        assert!(match_score("overwattch", "Overwatch", "") > 0.0);
        assert!(match_score("ovrewatch", "Overwatch", "") > 0.0);
        assert!(match_score("overwattch", "Overwatch", "") < match_score("ovrwtch", "Overwatch", ""));
        assert_eq!(match_score("fxif", "Firefox", ""), 0.0);
    }

    #[test]
    fn steps_over_the_grid() {
        let counts = [3, 18, 5];
        assert_eq!(step(counts, (0, 2), "next"), (1, 0));
        assert_eq!(step(counts, (0, 0), "prev"), (2, 4));
        assert_eq!(step(counts, (0, 1), "down"), (1, 2));
        assert_eq!(step(counts, (1, 3), "down"), (1, 12));
        assert_eq!(step(counts, (1, 12), "down"), (2, 3));
        assert_eq!(step(counts, (2, 3), "up"), (1, 12));
        assert_eq!(step(counts, (1, 4), "up"), (0, 1));
        assert_eq!(step([0, 0, 0], (1, 4), "up"), (1, 4));
    }
}
