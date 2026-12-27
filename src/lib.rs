// SPDX-License-Identifier: GPL-3.0-only

use sqlite::{OpenFlags, State};
use std::path::PathBuf;

const DEFAULT_LIMIT: u8 = 10;
const DEFAULT_SUGGESTION_LIMIT: u8 = 3;

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    pub word: String,
    pub defs: Vec<Definition>,
}

#[derive(Debug, Clone)]
pub struct Definition {
    pub def: String,
    pub speech_part: String,
    pub example: String,
}

// Searches for words beginning with `prefix`.
pub fn search_words(prefix: &str, limit: Option<u8>) -> Result<Vec<Entry>, sqlite::Error> {
    let connection = open_dictionary()?;
    let mut statement = connection.prepare(
        "SELECT id, word FROM words WHERE word LIKE ?1 || '%' ESCAPE '\\' ORDER BY CASE WHEN word NOT LIKE '% %' THEN 0 ELSE 1 END, LOWER(word) ASC LIMIT ?2",
    )?;
    statement.bind((1, escape_like(prefix).as_str()))?;
    statement.bind((2, i64::from(limit.unwrap_or(DEFAULT_LIMIT))))?;

    Ok(fetch_entries(&connection, &mut statement))
}

// Suggests up to `limit` (default 3) single alphabetic words close to `query`.
pub fn suggest_words(query: &str, limit: Option<u8>) -> Result<Vec<String>, sqlite::Error> {
    let limit = usize::from(limit.unwrap_or(DEFAULT_SUGGESTION_LIMIT));
    let query = query.trim();
    if limit == 0 || query.is_empty() {
        return Ok(Vec::new());
    }

    let query_chars: Vec<char> = query.chars().map(|c| c.to_ascii_lowercase()).collect();
    let query_len = query_chars.len();
    let max_distance = if query_len <= 4 { 1 } else { 2 };
    let min_len = query_len.saturating_sub(max_distance).max(2);
    let max_len = query_len.saturating_add(max_distance);

    let connection = open_dictionary()?;
    let mut statement = connection.prepare(
        "SELECT word FROM words \
         WHERE word NOT GLOB '*[^A-Za-z]*' \
           AND length(word) BETWEEN ?1 AND ?2",
    )?;
    statement.bind((1, i64::try_from(min_len).unwrap_or(i64::MAX)))?;
    statement.bind((2, i64::try_from(max_len).unwrap_or(i64::MAX)))?;

    let mut prev = vec![0; query_len + 1];
    let mut prev_prev = vec![0; query_len + 1];
    let mut curr = vec![0; query_len + 1];
    let mut matches = Vec::new();

    while let Ok(State::Row) = statement.next() {
        let word = statement.read::<String, _>(0).unwrap_or_default();
        if word.is_empty() {
            continue;
        }

        if let Some(distance) = osa_distance_bounded(
            &query_chars,
            &word,
            max_distance,
            &mut prev,
            &mut prev_prev,
            &mut curr,
        ) {
            let length_delta = word.len().abs_diff(query_len);
            let transposition_penalty =
                u8::from(distance != 1 || !is_adjacent_transposition(&query_chars, &word));
            matches.push((
                distance,
                transposition_penalty,
                length_delta,
                word.to_ascii_lowercase(),
                word,
            ));
        }
    }

    matches.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.4.cmp(&b.4))
    });

    let mut suggestions = Vec::with_capacity(limit);
    for (_, _, _, _, word) in matches {
        if suggestions
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&word))
        {
            continue;
        }
        suggestions.push(word);
        if suggestions.len() == limit {
            break;
        }
    }

    Ok(suggestions)
}

fn is_adjacent_transposition(query: &[char], word: &str) -> bool {
    let word_chars: Vec<char> = word.chars().map(|c| c.to_ascii_lowercase()).collect();
    if word_chars.len() != query.len() {
        return false;
    }

    let mut mismatches = word_chars
        .iter()
        .zip(query)
        .enumerate()
        .filter_map(|(index, (word_char, query_char))| (word_char != query_char).then_some(index));
    let Some(first) = mismatches.next() else {
        return false;
    };
    let Some(second) = mismatches.next() else {
        return false;
    };

    second == first + 1
        && mismatches.next().is_none()
        && word_chars[first] == query[second]
        && word_chars[second] == query[first]
}

// Returns the bounded OSA (restricted Damerau–Levenshtein) distance between `query` and ASCII `word`.
fn osa_distance_bounded(
    query: &[char],
    word: &str,
    max_distance: usize,
    prev: &mut Vec<usize>,
    prev_prev: &mut Vec<usize>,
    curr: &mut Vec<usize>,
) -> Option<usize> {
    let m = query.len();
    let word_len = word.chars().count();
    if m.abs_diff(word_len) > max_distance {
        return None;
    }
    if m == 0 {
        return (word_len <= max_distance).then_some(word_len);
    }
    if word_len == 0 {
        return (m <= max_distance).then_some(m);
    }

    for (index, value) in prev.iter_mut().enumerate().take(m + 1) {
        *value = index;
    }

    let mut prev_char = '\0';
    for (index, raw_char) in word.chars().enumerate() {
        let i = index + 1;
        let word_char = raw_char.to_ascii_lowercase();
        curr[0] = i;
        let mut row_min = i;

        for j in 1..=m {
            let query_char = query[j - 1];
            let cost = usize::from(word_char != query_char);
            let mut value = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);

            if i > 1 && j > 1 && word_char == query[j - 2] && prev_char == query[j - 1] {
                value = value.min(prev_prev[j - 2] + 1);
            }

            curr[j] = value;
            row_min = row_min.min(value);
        }

        if row_min > max_distance {
            return None;
        }

        prev_char = word_char;
        std::mem::swap(prev, curr);
        std::mem::swap(prev_prev, curr);
    }

    let distance = prev[m];
    (distance <= max_distance).then_some(distance)
}

// Returns up to `limit` random words.
pub fn random_words(limit: Option<u8>) -> Result<Vec<Entry>, sqlite::Error> {
    let connection = open_dictionary()?;
    let mut statement = match limit.unwrap_or(DEFAULT_LIMIT) {
        0 => return Ok(Vec::new()),
        1 => connection.prepare(
            "SELECT id, word FROM words \
             WHERE rowid >= 1 + abs(random() % (SELECT MAX(rowid) FROM words)) \
             ORDER BY rowid LIMIT 1",
        )?,
        limit => {
            let mut statement =
                connection.prepare("SELECT id, word FROM words ORDER BY RANDOM() LIMIT ?1")?;
            statement.bind((1, i64::from(limit)))?;
            statement
        }
    };

    Ok(fetch_entries(&connection, &mut statement))
}

fn open_dictionary() -> Result<sqlite::Connection, sqlite::Error> {
    sqlite::Connection::open_with_flags(get_dictionary_path(), OpenFlags::new().with_read_only())
}

fn fetch_entries(
    connection: &sqlite::Connection,
    statement: &mut sqlite::Statement<'_>,
) -> Vec<Entry> {
    let mut entries = vec![];
    while let Ok(State::Row) = statement.next() {
        let id = statement.read::<String, _>("id").unwrap_or_default();
        let word = statement.read::<String, _>("word").unwrap_or_default();
        let defs = fetch_word_definitions(connection, &id).unwrap_or_default();

        entries.push(Entry { id, word, defs });
    }

    entries
}

fn fetch_word_definitions(
    connection: &sqlite::Connection,
    word_id: &str,
) -> Result<Vec<Definition>, sqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT def, speech_part, example FROM definitions WHERE word_id = ?1 GROUP BY (id)",
    )?;
    statement.bind((1, word_id))?;

    let mut definitions: Vec<Definition> = vec![];
    while let Ok(State::Row) = statement.next() {
        definitions.push(Definition {
            def: statement.read::<String, _>("def").unwrap_or_default(),
            speech_part: statement
                .read::<String, _>("speech_part")
                .unwrap_or_default(),
            example: statement.read::<String, _>("example").unwrap_or_default(),
        });
    }

    Ok(definitions)
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn get_dictionary_path() -> PathBuf {
    const APP_ID: &str = "dev.cappsy.CosmicExtAppletDict";
    const DB_FILENAME: &str = "wordset.db";

    // Are we in dev mode?
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        let dev_path = exe_dir.join("../../resources/database/").join(DB_FILENAME);
        if dev_path.exists() {
            return dev_path.canonicalize().unwrap_or(dev_path);
        }
    }

    // Are we in the flatpak?
    if is_flatpak() {
        let flatpak_path = PathBuf::from("/app/share").join(APP_ID).join(DB_FILENAME);
        if flatpak_path.exists() {
            return flatpak_path;
        }
    }
    // Are we running on the host?
    else {
        let data_dirs = std::env::var("XDG_DATA_DIRS")
            .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());

        for dir in data_dirs.split(':') {
            let path = PathBuf::from(dir).join(APP_ID).join(DB_FILENAME);

            if path.exists() {
                return path;
            }
        }
    }

    // oh well
    PathBuf::from("/usr/share").join(APP_ID).join(DB_FILENAME)
}

#[cfg(feature = "flatpak")]
fn is_flatpak() -> bool {
    true
}

#[cfg(not(feature = "flatpak"))]
fn is_flatpak() -> bool {
    false
}

