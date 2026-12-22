//! Branding: the start-screen banner and the in-session message of the day.
//!
//! The imp mirrors `docs/assets/halo-daemon.svg` — a round orange daemon with a
//! golden halo, two horns, a grin and stubby legs — so the terminal, the site
//! and the README show the same mascot.
//!
//! The wordmark is not hand-copied text: it is rendered from a 5x7 bitmap font
//! in this file, so every letter has identical weight, spacing and height.
//! `wordmark` draws it with half blocks (four terminal rows) and
//! `wordmark_ascii` with `#` (seven rows) for clients or terminals that mangle
//! multi-byte characters.
//!
//! Art lines stay under 76 columns: an IRC line is capped at 512 bytes
//! including the numeric prefix, and narrow client windows wrap anything wider.

/// The halo daemon, drawn in ASCII so any client can show it.
pub const MASCOT: &str = r#"          .-~~~~~~~~~-.
        .'             '.
        (               )
        '.             .'
          '-.........-'

      \                   /
       \\               //
          .-'''''''''-.
        .'             '.
        (               )
        (               )
            o       o
        (               )
            \       /
              \___/
         (             )
          '.         .'
           '-.......-'
          _||_     _||_
        ~~~~~~~~~~~~~~~~~"#;

/// Bold 6x7 bitmaps, one string per pixel row, `1` for ink.
///
/// The glyphs are drawn here rather than lifted from a FIGfont: the popular
/// heavy banner fonts (`ansi_shadow`, `ansi_regular`) ship with no author or
/// licence line at all, so their shapes are not ours to embed. What is borrowed
/// from them is the technique — two-pixel stems for weight, plus a drop shadow.
const GLYPHS: &[(char, [&str; 7])] = &[
    (
        'S',
        [
            "011110", "110000", "110000", "011110", "000011", "000011", "011110",
        ],
    ),
    (
        'A',
        [
            "001100", "011110", "110011", "110011", "111111", "110011", "110011",
        ],
    ),
    (
        'I',
        [
            "111111", "001100", "001100", "001100", "001100", "001100", "111111",
        ],
    ),
    (
        'N',
        [
            "110011", "111011", "111111", "110111", "110011", "110011", "110011",
        ],
    ),
    (
        'T',
        [
            "111111", "001100", "001100", "001100", "001100", "001100", "001100",
        ],
    ),
    (
        'R',
        [
            "111110", "110011", "110011", "111110", "110110", "110011", "110011",
        ],
    ),
    (
        'C',
        [
            "011111", "110000", "110000", "110000", "110000", "110000", "011111",
        ],
    ),
    (
        'D',
        [
            "111110", "110011", "110011", "110011", "110011", "110011", "111110",
        ],
    ),
];

const BLANK: [&str; 7] = ["000000"; 7];
/// Glyph width in pixels, and the blank columns between glyphs.
const CELL: usize = 6;
const GAP: usize = 2;
/// The shadow drops straight down. Offsetting it right as well rounds a `D`
/// into an `O` at a glance, because the shadow fills the notch.
const SHADOW_ROW: usize = 1;

fn glyphs(text: &str) -> Vec<[&'static str; 7]> {
    text.chars()
        .map(|character| {
            GLYPHS
                .iter()
                .find(|(candidate, _)| *candidate == character.to_ascii_uppercase())
                .map(|(_, rows)| *rows)
                .unwrap_or(BLANK)
        })
        .collect()
}

fn inked(rows: &[&str; 7], row: usize, column: usize) -> bool {
    rows[row].as_bytes()[column] == b'1'
}

/// Lay the glyphs out on a pixel grid, returning the ink and the shadow.
fn canvas(text: &str) -> (Vec<Vec<bool>>, Vec<Vec<bool>>) {
    let letters = glyphs(text);
    let rows = 7 + SHADOW_ROW;
    let columns = letters
        .len()
        .checked_mul(CELL + GAP)
        .and_then(|width| width.checked_sub(GAP))
        .unwrap_or(0);
    let mut ink = vec![vec![false; columns]; rows];
    let mut shadow = vec![vec![false; columns]; rows];
    for (index, letter) in letters.iter().enumerate() {
        let left = index * (CELL + GAP);
        for row in 0..7 {
            for column in 0..CELL {
                if inked(letter, row, column) {
                    ink[row][column + left] = true;
                    shadow[row + SHADOW_ROW][column + left] = true;
                }
            }
        }
    }
    for row in 0..rows {
        for column in 0..columns {
            shadow[row][column] = shadow[row][column] && !ink[row][column];
        }
    }
    (ink, shadow)
}

/// Render the wordmark with half blocks and a drop shadow: four terminal rows.
pub fn wordmark(text: &str) -> Vec<String> {
    let (ink, shadow) = canvas(text);
    let rows = ink.len();
    let columns = ink.first().map_or(0, Vec::len);
    (0..rows.div_ceil(2))
        .map(|band| {
            let (top, bottom) = (band * 2, band * 2 + 1);
            let mut line = String::new();
            for column in 0..columns {
                let up = ink[top][column];
                let down = bottom < rows && ink[bottom][column];
                let shaded = shadow[top][column] || (bottom < rows && shadow[bottom][column]);
                line.push(match (up, down) {
                    (true, true) => '\u{2588}',  // full block
                    (true, false) => '\u{2580}', // upper half
                    (false, true) => '\u{2584}', // lower half
                    // One shade per cell: a per-pixel shadow would need
                    // one-eighth blocks and renders as a dimpled mess.
                    (false, false) if shaded => '\u{2591}',
                    (false, false) => ' ',
                });
            }
            line.trim_end().to_owned()
        })
        .collect()
}

/// Render with plain ASCII, for clients that mangle multi-byte characters.
pub fn wordmark_ascii(text: &str) -> Vec<String> {
    let letters = glyphs(text);
    (0..7)
        .map(|row| {
            let mut line = String::new();
            for (index, letter) in letters.iter().enumerate() {
                if index > 0 {
                    line.push_str(&" ".repeat(GAP));
                }
                for column in 0..CELL {
                    line.push(if inked(letter, row, column) { '#' } else { ' ' });
                }
            }
            line.trim_end().to_owned()
        })
        .collect()
}

/// The columns of art indentation the banner puts in front of everything, so
/// the imp, the wordmark and the tagline share one left edge instead of three.
const MARGIN: usize = 3;

/// Strip the common indentation from a block of art.
fn dedent(art: &str) -> Vec<String> {
    let indent = art
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    art.lines()
        .map(|line| line.get(indent..).unwrap_or("").trim_end().to_owned())
        .collect()
}

/// The start-screen banner: the imp, the wordmark and a tagline.
pub fn banner(plain: bool) -> Vec<String> {
    let margin = " ".repeat(MARGIN);
    // A blank line carries no margin: trailing spaces are noise in a terminal
    // and trip whitespace checks in the README.
    let mut lines: Vec<String> = dedent(MASCOT)
        .into_iter()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{margin}{line}")
            }
        })
        .collect();
    lines.push(String::new());
    // Stacked: SAINT over IRCD, so the lockup is narrow enough to sit under the
    // imp rather than sprawling past it.
    let mark: Vec<String> = if plain {
        let (top, bottom) = (wordmark_ascii("SAINT"), wordmark_ascii("IRCD"));
        // One blank row between the words: SAINT's shadow row otherwise touches
        // IRCD's caps and the two merge into a single mass.
        top.into_iter()
            .chain(std::iter::once(String::new()))
            .chain(bottom)
            .collect()
    } else {
        let (top, bottom) = (wordmark("SAINT"), wordmark("IRCD"));
        top.into_iter()
            .chain(std::iter::once(String::new()))
            .chain(bottom)
            .collect()
    };
    lines.extend(mark.into_iter().map(|row| {
        if row.is_empty() {
            String::new()
        } else {
            format!("{margin}{row}")
        }
    }));
    lines.push(String::new());
    lines.push(format!("{margin}a small single-server IRC daemon"));
    lines
}

/// The message of the day: the same mascot, the wordmark, and a command card.
pub fn motd(plain: bool) -> Vec<String> {
    let mut lines = banner(plain);
    lines.push(String::new());
    lines.push(format!("{VERSION} is up and watching over this channel."));
    lines.push(String::new());
    lines.push("  join        /join #room                walk into a room".to_owned());
    lines.push("  talk        hello                      type and press enter".to_owned());
    lines.push("  topic       /topic #room :text         set what the room is about".to_owned());
    lines.push("  invite only /quote MODE #room +i       only invited people get in".to_owned());
    lines.push("  keyed       /quote MODE #room +k s3cret    needs the key to enter".to_owned());
    lines.push("  capped      /quote MODE #room +l 5     at most five people".to_owned());
    lines.push("  banned      /quote MODE #room +b *!*@host   keep a host out".to_owned());
    lines.push("  leaving     /part #room  or  /quit :reason".to_owned());
    lines.push(String::new());
    lines.push("  rooms are in memory only: a restart clears them.".to_owned());
    lines.push("  be kind, and mind the halo.".to_owned());
    lines
}

/// The version string, shared by the banner, `VERSION` and `004`.
pub const VERSION: &str = concat!("SaintIRCd-", env!("CARGO_PKG_VERSION"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mascot_is_ascii_and_fits_a_frame() {
        assert!(MASCOT.is_ascii(), "the mascot must survive any client");
        for line in MASCOT.lines() {
            assert!(line.len() < 76, "too wide for a narrow client: {line:?}");
        }
        assert!(MASCOT.contains(".-~~~~~~~~~-."), "the halo is missing");
        assert!(MASCOT.contains("_||_"), "the legs are missing");
        assert!(MASCOT.contains("\\___/"), "the grin is missing");
    }

    /// The imp is built from mirrored placements, so its silhouette must be
    /// symmetric: any row read right-to-left has to equal itself with the
    /// brackets and slashes swapped.
    #[test]
    fn the_mascot_is_left_right_symmetric() {
        // Trailing spaces are trimmed from the constant, so the drawing's own
        // bounding box is rebuilt: strip the common indent, then pad every row
        // to the box width before mirroring it.
        let indent = MASCOT
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.len() - line.trim_start().len())
            .min()
            .unwrap();
        let width = MASCOT
            .lines()
            .map(|line| line.trim_end().len().saturating_sub(indent))
            .max()
            .unwrap();
        for line in MASCOT.lines() {
            let body = &line[indent.min(line.len())..];
            let mut padded: Vec<char> = body.trim_end().chars().collect();
            let at = padded.len();
            padded.resize(width, ' ');
            if at > width {
                panic!("row wider than the box: {line:?}");
            }
            let mirrored: Vec<char> = padded
                .iter()
                .rev()
                .map(|character| match character {
                    '(' => ')',
                    ')' => '(',
                    '/' => '\\',
                    '\\' => '/',
                    other => *other,
                })
                .collect();
            assert_eq!(
                padded.iter().collect::<String>(),
                mirrored.iter().collect::<String>(),
                "an asymmetric row: {line:?}"
            );
        }
    }

    /// Width in characters, not bytes: a half block is three bytes but one
    /// column, so `str::len` would overstate every line.
    fn columns(line: &str) -> usize {
        line.chars().count()
    }

    #[test]
    fn the_wordmark_renders_every_letter_at_equal_size() {
        let mark = wordmark("SAINT");
        assert_eq!(mark.len(), 4, "four terminal rows");
        // Five glyphs and the blank runs between them, plus the shadow row.
        let widest = mark.iter().map(|row| columns(row)).max().unwrap();
        assert_eq!(widest, 5 * CELL + 4 * GAP, "unexpected width: {widest}");
        let bottom = wordmark("IRCD");
        assert_eq!(bottom.len(), 4);
        assert!(
            columns(&bottom[0]) < widest,
            "the lower word must be narrower than the upper one"
        );
        assert!(
            mark.iter().any(|row| row.contains('\u{2588}')),
            "the wordmark must have solid strokes"
        );
        assert!(
            mark.iter().any(|row| row.contains('\u{2591}')),
            "the drop shadow is missing"
        );
        // A glyph that is missing renders as blank space instead of panicking.
        assert_eq!(wordmark("").len(), 4);
        assert!(wordmark("Z").iter().all(|row| row.trim().is_empty()));
    }

    /// Every letter must be distinguishable from every other, which is not
    /// something a human eye catches reliably at this size.
    #[test]
    fn no_two_distinct_letters_share_a_shape() {
        // The wordmark repeats a letter (the second I), so compare distinct
        // glyphs rather than every pair of positions.
        let mut letters: Vec<char> = "SAINTIRCD".chars().collect();
        letters.sort_unstable();
        letters.dedup();
        for (index, first) in letters.iter().enumerate() {
            for second in letters.iter().skip(index + 1) {
                assert_ne!(
                    glyphs(&first.to_string()),
                    glyphs(&second.to_string()),
                    "{first} and {second} render identically"
                );
            }
        }
    }

    #[test]
    fn the_ascii_wordmark_is_pure_ascii_and_seven_rows() {
        let mark = wordmark_ascii("SAINTIRCD");
        assert_eq!(mark.len(), 7);
        assert!(mark.iter().all(|row| row.is_ascii()));
        assert!(
            mark.iter().any(|row| row.contains("###")),
            "no ink in the fallback"
        );
    }

    #[test]
    fn the_banner_shares_one_left_edge() {
        let banner = banner(false);
        let indents: Vec<usize> = banner
            .iter()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.len() - line.trim_start().len())
            .collect();
        let smallest = *indents.iter().min().unwrap();
        assert_eq!(
            smallest, MARGIN,
            "the imp and the wordmark must share one left edge"
        );
    }

    #[test]
    fn both_banners_stay_within_the_line_budget() {
        for plain in [false, true] {
            let banner = banner(plain);
            assert!(banner.len() > 12, "the banner should include the art");
            for line in &banner {
                assert!(
                    columns(line) < 76,
                    "too many columns for a narrow client ({plain}): {line:?}"
                );
            }
            // Worst case on the wire: numeric prefix, a nine-letter nick, ` :- `,
            // CRLF, and a trailing space for the negation. Block characters are
            // three bytes each, so the byte budget is checked, not the columns.
            let widest_bytes = banner.iter().map(String::len).max().unwrap();
            let frame = ":saintircd.local 372 ".len() + 9 + " :- ".len() + widest_bytes + 3;
            assert!(
                frame < 512,
                "the greeting would not fit an IRC frame: {frame} bytes"
            );
        }
    }
}
