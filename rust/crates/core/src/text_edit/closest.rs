//! What `edit_file` can say when all three matching layers came up empty:
//! where in the file the `old_string` most nearly is, and which lines differ.
//!
//! Without it a miss says only "not found", and the usual reaction is to
//! retype `old_string` from memory — which costs a round trip and brings drift
//! of its own. A near match that clears the threshold hands the model the file's
//! own lines to copy; anything less close gets no guess at all, because a
//! plausible-looking wrong "closest match" is worse than none.

use super::fold;
use super::normalize_newlines;

/// Below this, the target is not in this file in any form worth pointing at.
const MIN_SIMILARITY_PERCENT: usize = 60;
/// A longer `old_string` is taken to be a different target altogether.
const MAX_OLD_CHARS: usize = 2_000;
const MAX_FILE_LINES: usize = 10_000;
/// More differing lines than this and a listing would only invite retyping
/// the block between them from memory; a read is the better advice.
pub(crate) const MAX_LISTED_LINES: usize = 3;
/// Quoted lines are cut here so one pathological line cannot flood the error.
const MAX_QUOTED_CHARS: usize = 120;
/// With no line of `old_string` surviving anywhere in the file, only a short
/// block is worth a scan of every window.
const MAX_UNSEEDED_OLD_CHARS: usize = 256;
const MAX_DISTANCE_CELLS: usize = 30_000_000;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ClosestMatch {
    /// 1-based file line the nearest window starts on.
    pub start_line: usize,
    /// Lines in the file window, which may be one more or one fewer than
    /// `old_string` has.
    pub window_lines: usize,
    pub similarity_percent: usize,
    pub shape: ClosestShape,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ClosestShape {
    /// Few enough differences to list; `drift` is zero when the line counts
    /// agree.
    Listed {
        lines: Vec<LineDifference>,
        drift: LineDrift,
    },
    /// Too far apart to list: `changed_lines` in-place differences, `drift`
    /// whole lines one side has and the other lacks.
    TooFar {
        changed_lines: usize,
        drift: LineDrift,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct LineDifference {
    pub file_line: usize,
    /// 1-based line within `old_string`.
    pub your_line: usize,
    /// Both quoted as Rust debug strings, so a tab or a trailing space shows.
    pub file_text: String,
    pub your_text: String,
    pub first_difference: FirstDifference,
}

/// The first character (1-based column, in the model's line) where the two
/// lines stop agreeing once punctuation is folded. `None` on a side means that
/// line ends there.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct FirstDifference {
    pub column: usize,
    pub yours: Option<char>,
    pub file: Option<char>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct LineDrift {
    pub your_extra: usize,
    pub your_extra_all_blank: bool,
    pub file_extra: usize,
    pub file_extra_all_blank: bool,
}

impl LineDrift {
    pub(crate) fn lines(&self) -> usize {
        self.your_extra + self.file_extra
    }
}

pub(crate) fn closest_match(current: &str, old: &str) -> Option<ClosestMatch> {
    let old = normalize_newlines(old);
    let old_lines = trimmed_lines(&old);
    if old_lines.is_empty() {
        return None;
    }
    let folded_old: Vec<Vec<char>> = old_lines.iter().map(|line| fold(line).chars).collect();
    let old_block = join_lines(&folded_old);
    if old_block.is_empty() || old_block.len() > MAX_OLD_CHARS {
        return None;
    }

    if trimmed_line_count(current) > MAX_FILE_LINES {
        return None;
    }
    let current = normalize_newlines(current);
    let file_lines = trimmed_lines(&current);
    let height = old_lines.len();
    if file_lines.len() < height {
        return None;
    }
    let folded_file: Vec<Vec<char>> = file_lines.iter().map(|line| fold(line).chars).collect();
    let mut prefix_chars = vec![0usize; folded_file.len() + 1];
    for (index, line) in folded_file.iter().enumerate() {
        prefix_chars[index + 1] = prefix_chars[index] + line.len();
    }
    let window_chars = |(start, lines): (usize, usize)| {
        lines - 1 + prefix_chars[start + lines] - prefix_chars[start]
    };

    let windows = candidate_windows(&folded_old, &folded_file, old_block.len(), window_chars)?;
    // similarity ≥ 60% ⇔ distance ≤ 40% of the block.
    let max_distance = old_block.len() * (100 - MIN_SIMILARITY_PERCENT) / 100;
    let mut best: Option<((usize, usize), usize)> = None;
    let mut cells = 0usize;
    for window in windows {
        let bound = match best {
            Some((_, 0)) => break,
            Some((_, distance)) => distance - 1,
            None => max_distance,
        };
        if window_chars(window).abs_diff(old_block.len()) > bound {
            continue;
        }
        cells += old_block.len() * (2 * bound + 1);
        if cells > MAX_DISTANCE_CELLS {
            break;
        }
        let (start, lines) = window;
        let text = join_lines(&folded_file[start..start + lines]);
        if let Some(distance) = banded_edit_distance(&old_block, &text, bound) {
            best = Some((window, distance));
        }
    }
    let ((start, window_lines), distance) = best?;
    let similarity_percent =
        ((old_block.len() - distance) * 100 + old_block.len() / 2) / old_block.len();

    let range = start..start + window_lines;
    let alignment = align(
        &old_lines,
        &folded_old,
        &file_lines[range.clone()],
        &folded_file[range],
        start,
    );
    let changed_lines = alignment.changed.len();
    let shape = if changed_lines > MAX_LISTED_LINES || alignment.drift.lines() > MAX_LISTED_LINES {
        ClosestShape::TooFar {
            changed_lines,
            drift: alignment.drift,
        }
    } else if changed_lines == 0 && alignment.drift.lines() == 0 {
        // Equal once folded, yet no layer matched: only trailing blank lines,
        // which this view trims, can differ. Nothing here would help.
        return None;
    } else {
        ClosestShape::Listed {
            lines: alignment.changed,
            drift: alignment.drift,
        }
    };
    Some(ClosestMatch {
        start_line: start + 1,
        window_lines,
        similarity_percent,
        shape,
    })
}

/// `(start, lines)` windows worth measuring, most promising first. Every line
/// of `old_string` found verbatim (folded) in the file is a seed, and the
/// rarest seed pins the fewest windows — so the cost follows the file's
/// repetition, not its length, and a match deep in the file is found as
/// readily as one near the top. With no verbatim line, a seed that ignores
/// leading whitespace catches the common tab-vs-spaces drift; indentation is
/// still not forgiven by the match itself, only used to aim the scan.
///
/// Without any seed, every window is a candidate (for a short block). They are
/// ranked by length closeness like seeded ones, so a block late in the file is
/// still measured before the distance budget runs out.
///
/// Heights one either side of the block's are tried too, with the start
/// allowed to slip by one: a block with one line too many or too few would
/// otherwise be measured against a window carrying a line of unrelated framing,
/// and a short block can drop below the threshold on that alone.
fn candidate_windows(
    folded_old: &[Vec<char>],
    folded_file: &[Vec<char>],
    old_chars: usize,
    window_chars: impl Fn((usize, usize)) -> usize,
) -> Option<Vec<(usize, usize)>> {
    let height = folded_old.len();
    let heights: Vec<usize> = [height, height - 1, height + 1]
        .into_iter()
        .filter(|lines| (1..=folded_file.len()).contains(lines))
        .collect();
    let seed = find_seed(
        folded_old,
        folded_file,
        /*ignore_leading_whitespace*/ false,
        /*include_blank*/ false,
    )
    .or_else(|| {
        find_seed(
            folded_old,
            folded_file,
            /*ignore_leading_whitespace*/ true,
            /*include_blank*/ false,
        )
    })
    .or_else(|| {
        // A short block still gets the exhaustive unseeded scan below; a
        // blank line elsewhere must not pin it to the wrong place. A long
        // block has no such scan, so a blank line is its last seed.
        if old_chars <= MAX_UNSEEDED_OLD_CHARS {
            return None;
        }
        find_seed(
            folded_old,
            folded_file,
            /*ignore_leading_whitespace*/ false,
            /*include_blank*/ true,
        )
        .or_else(|| {
            find_seed(
                folded_old,
                folded_file,
                /*ignore_leading_whitespace*/ true,
                /*include_blank*/ true,
            )
        })
    });
    let starts: Vec<usize> = match seed {
        Some((offset, hits)) => hits
            .into_iter()
            .filter_map(|hit| hit.checked_sub(offset))
            .flat_map(|start| [start, start + 1].into_iter().chain(start.checked_sub(1)))
            .collect(),
        None if old_chars <= MAX_UNSEEDED_OLD_CHARS => (0..folded_file.len()).collect(),
        None => return None,
    };
    let mut windows: Vec<(usize, usize)> = heights
        .iter()
        .flat_map(|&lines| starts.iter().map(move |&start| (start, lines)))
        .filter(|&(start, lines)| start + lines <= folded_file.len())
        .collect();
    let mut seen = std::collections::HashSet::new();
    windows.retain(|window| seen.insert(*window));
    // Rank by promise so the distance budget is spent on the likeliest windows
    // first instead of quietly favouring the top of the file.
    windows.sort_by_key(|window| window_chars(*window).abs_diff(old_chars));
    Some(windows)
}

/// The rarest line of `old_string` found in the file, paired with every file
/// line it matches. Blank and whitespace-only lines are only consulted when
/// `include_blank` is set — for long blocks, as a fallback after both
/// non-blank passes — so an empty line elsewhere cannot hide the trimmed seed
/// or replace a short block's exhaustive scan, while a long block with a blank
/// line still gets a seed when its code lines drifted too far.
fn find_seed(
    folded_old: &[Vec<char>],
    folded_file: &[Vec<char>],
    ignore_leading_whitespace: bool,
    include_blank: bool,
) -> Option<(usize, Vec<usize>)> {
    // Trim each file line once; scanning its leading whitespace per old line
    // would multiply a long indent by the old block's line count.
    let file_lines: Vec<&[char]> = folded_file
        .iter()
        .map(|line| seed_text(line, ignore_leading_whitespace))
        .collect();
    folded_old
        .iter()
        .enumerate()
        .map(|(offset, line)| {
            let line = seed_text(line, ignore_leading_whitespace);
            let blank = line.iter().all(|character| character.is_whitespace());
            let hits: Vec<usize> = if blank && !include_blank {
                Vec::new()
            } else {
                file_lines
                    .iter()
                    .enumerate()
                    .filter(|(_, file_line)| **file_line == line)
                    .map(|(index, _)| index)
                    .collect()
            };
            (offset, hits)
        })
        .filter(|(_, hits)| !hits.is_empty())
        .min_by_key(|(_, hits)| hits.len())
}

fn seed_text(line: &[char], ignore_leading_whitespace: bool) -> &[char] {
    if !ignore_leading_whitespace {
        return line;
    }
    let start = line
        .iter()
        .position(|character| !character.is_whitespace())
        .unwrap_or(line.len());
    &line[start..]
}

/// Lines of a logical-LF text, without the empty lines a trailing newline
/// (or several) leaves at the end.
fn trimmed_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// What [`trimmed_lines`] would count, without normalizing the text first.
/// Otherwise a file over the ceiling paid for a full copy just to be refused.
fn trimmed_line_count(text: &str) -> usize {
    let mut end = text.len();
    loop {
        if text[..end].ends_with("\r\n") {
            end -= 2;
        } else if text[..end].ends_with('\n') {
            end -= 1;
        } else {
            break;
        }
    }
    let trimmed = &text[..end];
    if trimmed.is_empty() {
        0
    } else {
        trimmed
            .bytes()
            .filter(|&byte| byte == b'\n')
            .count()
            .saturating_add(1)
    }
}

fn join_lines(lines: &[Vec<char>]) -> Vec<char> {
    let mut joined = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            joined.push('\n');
        }
        joined.extend_from_slice(line);
    }
    joined
}

/// Levenshtein distance when it is at most `max_distance`, computed only
/// inside that band so the cost is block length × band, not block × window.
fn banded_edit_distance(left: &[char], right: &[char], max_distance: usize) -> Option<usize> {
    if left.len().abs_diff(right.len()) > max_distance {
        return None;
    }
    let over = max_distance + 1;
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    let mut row = vec![over; right.len() + 1];
    for i in 1..=left.len() {
        let low = i.saturating_sub(max_distance);
        let high = right.len().min(i + max_distance);
        row.fill(over);
        let mut left_cell = over;
        if low == 0 {
            left_cell = i;
            row[0] = i;
        }
        for j in low.max(1)..=high {
            let substitution = previous[j - 1] + usize::from(left[i - 1] != right[j - 1]);
            let value = substitution
                .min(previous[j] + 1)
                .min(left_cell + 1)
                .min(over);
            row[j] = value;
            left_cell = value;
        }
        std::mem::swap(&mut previous, &mut row);
    }
    let distance = previous[right.len()];
    (distance <= max_distance).then_some(distance)
}

struct Alignment {
    changed: Vec<LineDifference>,
    drift: LineDrift,
}

/// Pair the block's lines with the window's by a longest common subsequence
/// of folded lines. Position-by-position comparison cannot tell "one extra
/// blank line" from "every line after it differs": one shifted line would mask
/// the real difference behind a wall of phantom ones.
///
/// Between two anchors, leftover lines pair off in order as in-place changes
/// and only the surplus counts as drift (see [`split_gap`]). File lines left
/// over at the window's edges are the window's framing, not something the
/// model left out, so they are not drift.
fn align(
    your_lines: &[&str],
    your_folded: &[Vec<char>],
    file_lines: &[&str],
    file_folded: &[Vec<char>],
    window_start: usize,
) -> Alignment {
    let anchors = common_lines(your_folded, file_folded);
    let mut changed = Vec::new();
    let mut your_surplus: Vec<&str> = Vec::new();
    let mut file_surplus: Vec<&str> = Vec::new();
    let mut gap_start = (0usize, 0usize);
    let gap_count = anchors.len() + 1;
    for (gap, gap_end) in anchors
        .iter()
        .copied()
        .chain(std::iter::once((your_lines.len(), file_lines.len())))
        .enumerate()
    {
        let paired = (gap_end.0 - gap_start.0).min(gap_end.1 - gap_start.1);
        let leading = gap == 0;
        let trailing = gap == gap_count - 1;
        let (your_paired, your_left) =
            split_gap(your_lines, gap_start.0..gap_end.0, paired, leading);
        let (file_paired, file_left) =
            split_gap(file_lines, gap_start.1..gap_end.1, paired, leading);
        for (your_index, file_index) in your_paired.into_iter().zip(file_paired) {
            changed.push(LineDifference {
                file_line: window_start + file_index + 1,
                your_line: your_index + 1,
                file_text: quoted(file_lines[file_index]),
                your_text: quoted(your_lines[your_index]),
                first_difference: first_difference(your_lines[your_index], file_lines[file_index]),
            });
        }
        your_surplus.extend(your_left.into_iter().map(|index| your_lines[index]));
        // File lines left over at the window's edges are its framing.
        if !leading && !trailing {
            file_surplus.extend(file_left.into_iter().map(|index| file_lines[index]));
        }
        gap_start = (gap_end.0 + 1, gap_end.1 + 1);
    }
    let all_blank = |lines: &[&str]| lines.iter().all(|line| line.trim().is_empty());
    Alignment {
        changed,
        drift: LineDrift {
            your_extra: your_surplus.len(),
            your_extra_all_blank: !your_surplus.is_empty() && all_blank(&your_surplus),
            file_extra: file_surplus.len(),
            file_extra_all_blank: !file_surplus.is_empty() && all_blank(&file_surplus),
        },
    }
}

/// Pick which of a gap's lines pair off as in-place changes (`keep` of them,
/// in order) and which are surplus. Blank lines go to the surplus first — an
/// extra blank line is the commonest drift, and pairing it against a real
/// line would report a phantom change and hide the actual one. After that the
/// surplus comes from the far end: the start of the leading gap, whose anchor
/// is below it, and the end of every other.
fn split_gap(
    lines: &[&str],
    gap: std::ops::Range<usize>,
    keep: usize,
    leading: bool,
) -> (Vec<usize>, Vec<usize>) {
    let mut surplus_left = gap.len() - keep;
    let mut surplus = Vec::new();
    for index in gap.clone() {
        if surplus_left > 0 && lines[index].trim().is_empty() {
            surplus.push(index);
            surplus_left -= 1;
        }
    }
    let mut rest: Vec<usize> = gap.filter(|index| !surplus.contains(index)).collect();
    let far_end: Vec<usize> = if leading {
        rest.drain(..surplus_left).collect()
    } else {
        rest.split_off(rest.len() - surplus_left)
    };
    surplus.extend(far_end);
    surplus.sort_unstable();
    (rest, surplus)
}

/// Index pairs of one longest common subsequence, in order.
fn common_lines(left: &[Vec<char>], right: &[Vec<char>]) -> Vec<(usize, usize)> {
    let mut lengths = vec![vec![0usize; right.len() + 1]; left.len() + 1];
    for i in (0..left.len()).rev() {
        for j in (0..right.len()).rev() {
            lengths[i][j] = if left[i] == right[j] {
                lengths[i + 1][j + 1] + 1
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut pairs = Vec::new();
    while i < left.len() && j < right.len() {
        if left[i] == right[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if lengths[i + 1][j] >= lengths[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// Compared folded, so a curly quote early in the line does not hide the
/// difference that actually stopped the match; reported in the model's own
/// characters, at the model's own column.
fn first_difference(yours: &str, file: &str) -> FirstDifference {
    let your_folded = fold(yours);
    let file_folded = fold(file);
    let index = your_folded
        .chars
        .iter()
        .zip(&file_folded.chars)
        .take_while(|(left, right)| left == right)
        .count();
    let original = |text: &str, folded: &super::Folded| {
        if index < folded.chars.len() {
            text[folded.span_start(index)..].chars().next()
        } else {
            None
        }
    };
    let column = if index < your_folded.chars.len() {
        yours[..your_folded.span_start(index)].chars().count() + 1
    } else {
        yours.chars().count() + 1
    };
    FirstDifference {
        column,
        yours: original(yours, &your_folded),
        file: original(file, &file_folded),
    }
}

fn quoted(line: &str) -> String {
    let (prefix, truncated) = kloop_protocol::char_prefix(line, MAX_QUOTED_CHARS);
    let mut out = format!("{prefix:?}");
    if truncated {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `closest_match` refuses a file over the line ceiling before it copies
    /// it into logical LF form, so the count must match `trimmed_lines`.
    #[test]
    fn trimmed_line_count_matches_trimmed_lines() {
        for text in [
            "",
            "\n",
            "\n\n",
            "a",
            "a\n",
            "a\nb\n",
            "a\nb\n\n",
            "a\r\nb\r\n",
            "a\r\n\r\n",
            "a\r\n\n",
            "a\n \n",
        ] {
            assert_eq!(
                trimmed_line_count(text),
                trimmed_lines(&super::super::normalize_newlines(text)).len(),
                "{text:?}"
            );
        }
    }

    fn lines(range: std::ops::RangeInclusive<usize>) -> String {
        range
            .map(|n| format!("let value_{n} = compute({n});\n"))
            .collect()
    }

    #[test]
    fn one_character_off_lists_the_line_and_the_character() {
        let file = lines(1..=20);
        let old = "let value_7 = compute(7);\nlet value_8 = compute[8);\nlet value_9 = compute(9);";
        assert_eq!(
            closest_match(&file, old),
            Some(ClosestMatch {
                start_line: 7,
                window_lines: 3,
                similarity_percent: 99,
                shape: ClosestShape::Listed {
                    lines: vec![LineDifference {
                        file_line: 8,
                        your_line: 2,
                        file_text: "\"let value_8 = compute(8);\"".into(),
                        your_text: "\"let value_8 = compute[8);\"".into(),
                        first_difference: FirstDifference {
                            column: 22,
                            yours: Some('['),
                            file: Some('('),
                        },
                    }],
                    drift: LineDrift::default(),
                },
            })
        );
    }

    #[test]
    fn an_extra_blank_line_is_named_as_line_count_drift() {
        let file = lines(1..=20);
        let old =
            "let value_7 = compute(7);\n\nlet value_8 = compute(8);\nlet value_9 = compute(9);";
        assert_eq!(
            closest_match(&file, old),
            Some(ClosestMatch {
                start_line: 7,
                window_lines: 3,
                similarity_percent: 99,
                shape: ClosestShape::Listed {
                    lines: Vec::new(),
                    drift: LineDrift {
                        your_extra: 1,
                        your_extra_all_blank: true,
                        file_extra: 0,
                        file_extra_all_blank: false,
                    },
                },
            })
        );
    }

    #[test]
    fn more_than_three_changed_lines_is_too_far_to_list() {
        let file = lines(1..=20);
        let old = "let value_7 = compute(7);\nlet value_8 = compute(80);\nlet value_9 = compute(90);\n\
                   let value_10 = compute(100);\nlet value_11 = compute(110);";
        assert_eq!(
            closest_match(&file, old),
            Some(ClosestMatch {
                start_line: 7,
                window_lines: 5,
                similarity_percent: 97,
                shape: ClosestShape::TooFar {
                    changed_lines: 4,
                    drift: LineDrift::default(),
                },
            })
        );
    }

    #[test]
    fn more_than_three_whole_lines_of_drift_is_too_far_to_list() {
        let file = lines(1..=40);
        let old = lines(10..=30).replace("compute(20);\n", "compute(20);\n\n\n\n\n");
        assert_eq!(
            closest_match(&file, &old),
            Some(ClosestMatch {
                start_line: 9,
                window_lines: 24,
                similarity_percent: 85,
                shape: ClosestShape::TooFar {
                    changed_lines: 0,
                    drift: LineDrift {
                        your_extra: 4,
                        your_extra_all_blank: true,
                        file_extra: 0,
                        file_extra_all_blank: false,
                    },
                },
            })
        );
    }

    #[test]
    fn nothing_close_enough_gives_no_guess() {
        let file = lines(1..=20);
        assert_eq!(closest_match(&file, "fn entirely_unrelated() {}"), None);
    }

    #[test]
    fn an_oversized_old_string_is_not_searched() {
        let file = lines(1..=200);
        let old: String = lines(1..=100).replace("compute(50)", "compute(5O)");
        assert!(old.len() > MAX_OLD_CHARS);
        assert_eq!(closest_match(&file, &old), None);
    }

    #[test]
    fn crlf_files_compare_without_their_carriage_returns() {
        let file = lines(1..=5).replace('\n', "\r\n");
        let old = "let value_3 = compute(3):";
        assert_eq!(
            closest_match(&file, old),
            Some(ClosestMatch {
                start_line: 3,
                window_lines: 1,
                similarity_percent: 96,
                shape: ClosestShape::Listed {
                    lines: vec![LineDifference {
                        file_line: 3,
                        your_line: 1,
                        file_text: "\"let value_3 = compute(3);\"".into(),
                        your_text: "\"let value_3 = compute(3):\"".into(),
                        first_difference: FirstDifference {
                            column: 25,
                            yours: Some(':'),
                            file: Some(';'),
                        },
                    }],
                    drift: LineDrift::default(),
                },
            })
        );
    }

    /// The column is found after folding, so the curly quotes that the
    /// tolerant layer would have forgiven do not claim to be the difference.
    #[test]
    fn first_difference_skips_what_folding_forgives() {
        assert_eq!(
            first_difference("say \"hi\" to bob", "say “hi” to rob"),
            FirstDifference {
                column: 13,
                yours: Some('b'),
                file: Some('r'),
            }
        );
        assert_eq!(
            first_difference("abc", "abcd"),
            FirstDifference {
                column: 4,
                yours: None,
                file: Some('d'),
            }
        );
    }

    /// Indentation drift (spaces vs tabs) is the commonest reason no line
    /// survives verbatim; a deep block must still be found, not run out of
    /// budget near the top of the file.
    #[test]
    fn a_deep_block_is_found_despite_leading_whitespace_drift() {
        let mut file_lines: Vec<String> = (1..=3000)
            .map(|n| format!("\tlet filler_{n} = compute({n});"))
            .collect();
        let target = [
            "\tfn target() {",
            "\t    let x = 1;",
            "\t    let y = 2;",
            "\t    x + y",
            "\t}",
        ];
        for (offset, line) in target.iter().enumerate() {
            file_lines[2499 + offset] = (*line).to_string();
        }
        let file = file_lines.join("\n");
        let old = "    fn target() {\n        let x = 1;\n        let y = 2;\n        x + y\n    }";
        let closest = closest_match(&file, old).expect("closest match");
        assert_eq!(closest.start_line, 2500);
        assert_eq!(closest.window_lines, 5);
    }

    /// A blank line in `old_string` must not pin the search around a stray
    /// exact blank line elsewhere when the real block has a tab-only blank.
    #[test]
    fn a_stray_blank_line_does_not_hide_the_trimmed_seed() {
        let mut lines: Vec<String> = (0..60).map(|n| format!("let filler_{n} = {n};")).collect();
        lines[2] = String::new();
        lines[40] = "\tlet alpha = 1;".into();
        lines[41] = "\t".into();
        lines[42] = "\tlet beta = 2;".into();
        let file = lines.join("\n");
        let old = "let alpha = 1;\n\nlet beta = 2;";
        let closest = closest_match(&file, old).expect("closest match");
        assert_eq!(closest.start_line, 41);
        assert_eq!(closest.window_lines, 3);
    }

    /// A long block (over the unseeded scan limit) whose code lines each drifted
    /// one character still uses its blank line as a fallback seed.
    #[test]
    fn a_long_block_uses_a_blank_line_as_a_fallback_seed() {
        let head = format!("{}A{}", "x".repeat(64), "y".repeat(64));
        let tail = format!("{}B{}", "x".repeat(64), "z".repeat(64));
        let old = format!("{head}\n\n{tail}");
        assert!(old.chars().count() > MAX_UNSEEDED_OLD_CHARS);
        let mut lines: Vec<String> = (0..30).map(|n| format!("let filler_{n} = {n};")).collect();
        lines[9] = head.replacen('A', "Q", 1);
        lines[10] = String::new();
        lines[11] = tail.replacen('B', "R", 1);
        let file = lines.join("\n");
        let closest = closest_match(&file, &old).expect("closest match");
        assert_eq!(closest.start_line, 10);
        assert_eq!(closest.window_lines, 3);
    }

    /// For a short block, a stray exact blank line must not replace the
    /// exhaustive unseeded scan that finds the real block nearby.
    #[test]
    fn a_stray_blank_line_does_not_replace_a_short_blocks_full_scan() {
        let mut lines: Vec<String> = (0..50).map(|n| format!("let filler_{n} = {n};")).collect();
        lines[2] = String::new();
        lines[30] = "\tlet alpha = 11;".into();
        lines[31] = "\t".into();
        lines[32] = "\tlet beta = 22;".into();
        let file = lines.join("\n");
        let old = "let alpha = 1;\n\nlet beta = 2;";
        let closest = closest_match(&file, old).expect("closest match");
        assert_eq!(closest.start_line, 31);
        assert_eq!(closest.window_lines, 3);
    }

    /// Equal-length unrelated windows must not push a later near-match out of
    /// reach: the scan does not cap the candidate list before measuring.
    #[test]
    fn a_match_after_many_equal_length_windows_is_still_found() {
        let mut file_lines = vec!["let filler = 01;".to_string(); 300];
        file_lines.push("let target = 11;".to_string());
        let file = file_lines.join("\n");
        let closest = closest_match(&file, "let target = 10;").expect("closest match");
        assert_eq!(closest.start_line, 301);
        assert_eq!(closest.window_lines, 1);
    }

    /// When no line matches even after trimming, the unseeded scan still ranks
    /// windows by length before spending its distance budget, so a block at
    /// line 2500 is reachable instead of stopping around line 900.
    #[test]
    fn an_unseeded_scan_ranks_windows_by_length_before_budget() {
        let target: Vec<String> = (1..=5)
            .map(|n| format!("let value_{n} = compute({n});"))
            .collect();
        let old: String = (1..=5)
            .map(|n| format!("let value_{n} = compute({n}0);"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut file_lines = vec!["let f = 1;".to_string(); 3000];
        for (offset, line) in target.iter().enumerate() {
            file_lines[2499 + offset] = line.clone();
        }
        let file = file_lines.join("\n");
        let closest = closest_match(&file, &old).expect("closest match");
        assert_eq!(closest.start_line, 2500);
        assert_eq!(closest.window_lines, 5);
    }

    #[test]
    fn banded_distance_stops_at_its_bound() {
        let chars = |text: &str| text.chars().collect::<Vec<_>>();
        assert_eq!(
            banded_edit_distance(&chars("kitten"), &chars("sitting"), 3),
            Some(3)
        );
        assert_eq!(
            banded_edit_distance(&chars("kitten"), &chars("sitting"), 2),
            None
        );
        assert_eq!(banded_edit_distance(&chars(""), &chars("ab"), 2), Some(2));
    }
}
