//! Fitting long names and folders into the room a row has (design audit v2, part 1).
//!
//! A name is cut in the middle, so its start, the first match and the extension stay
//! readable. A path is cut between its folders, as Windows does it: the folders from the top
//! down stay, as many as fit, and the last one. Both cut only between grapheme clusters (what a reader takes for one
//! character: an emoji sequence, a letter and its accents), and measure with a width the
//! caller gives: `name_in` and `folder_in` take any width, such as an estimate of pixels;
//! `name` and `folder`, which the tests use, count clusters.

use unicode_segmentation::UnicodeSegmentation;

/// A piece of a fitted name, and whether it is part of a match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub hit: bool,
}

const CUT: &str = "…";

/// Where the grapheme clusters of `s` begin, and its length at the end.
fn bounds(s: &str) -> Vec<usize> {
    let mut b: Vec<usize> = s.grapheme_indices(true).map(|(i, _)| i).collect();
    b.push(s.len());
    b
}

/// `name` in at most `max` grapheme clusters, `hits` (byte ranges of `name`) marked. Never
/// shorter than five clusters, whatever `max` says.
#[cfg(test)]
pub fn name(name: &str, hits: &[(usize, usize)], max: usize) -> Vec<Piece> {
    name_in(name, hits, max as f32, |_| 1.0)
}

/// `name` cut to fit `room` as measured by `width` (of one grapheme cluster, and of the
/// ellipsis), `hits` (byte ranges of `name`, widened to whole clusters) marked: the longest
/// cut that fits, or the five-cluster floor.
///
/// Prefix sums of the widths give each candidate cut's width at once, so trying every
/// candidate from the longest down costs O(n) in all. A name that fits, as most do, needs
/// none of it (`fits`).
pub fn name_in(
    name: &str,
    hits: &[(usize, usize)],
    room: f32,
    width: impl Fn(&str) -> f32,
) -> Vec<Piece> {
    if !fits(name, room, &width) {
        return cut_in(name, hits, room, width);
    }
    let hits: Vec<(usize, usize)> = hits
        .iter()
        .filter(|&&(a, z)| a < z && z <= name.len())
        .map(|&hit| widened(name, hit))
        .collect();
    let mut out = Vec::with_capacity(2 * hits.len() + 1);
    split(name, 0, name.len(), &hits, &mut out);
    out
}

/// The byte range `a..z` of `name`, widened to whole clusters.
fn widened(name: &str, (a, z): (usize, usize)) -> (usize, usize) {
    // Every byte of ASCII is a cluster, but for a line break of two.
    if name.is_ascii() && !name.contains("\r\n") {
        return (a, z);
    }
    let mut from = 0;
    for (at, _) in name.grapheme_indices(true) {
        if at <= a {
            from = at;
        }
        if at >= z {
            return (from, at);
        }
    }
    (from, name.len())
}

/// Bytes `from..to` of `name`, split where the matches `hits` start and end.
fn split(name: &str, from: usize, to: usize, hits: &[(usize, usize)], out: &mut Vec<Piece>) {
    let mut at = from;
    while at < to {
        let inside = hits.iter().find(|&&(a, z)| a <= at && at < z);
        let end = match inside {
            Some(&(_, z)) => z.min(to),
            None => hits
                .iter()
                .map(|&(a, _)| a)
                .filter(|&a| a > at)
                .min()
                .unwrap_or(to)
                .min(to),
        };
        out.push(Piece {
            text: name[at..end].to_string(),
            hit: inside.is_some(),
        });
        at = end;
    }
}

/// Whether `name_in` keeps `name` whole: it fits `room`, or it is at its shortest already. The
/// same sums with the same roundings as in `cut_in`, but nothing is kept of them.
pub fn fits(name: &str, room: f32, width: impl Fn(&str) -> f32) -> bool {
    let (mut n, mut sum) = (0usize, 0.0f32);
    for g in name.graphemes(true) {
        n += 1;
        sum += width(g);
    }
    let max = first_try(n, sum, room);
    n <= max.max(5) && (sum <= room || max <= 5)
}

/// How many clusters to try first for a name of `n` clusters `sum` wide in all: as many as
/// fit `room` by the name's own average width.
fn first_try(n: usize, sum: f32, room: f32) -> usize {
    let mean = sum / n.max(1) as f32;
    if mean > 0.0 {
        ((room / mean).floor().max(0.0) as usize).min(n)
    } else {
        n
    }
}

fn cut_in(
    name: &str,
    hits: &[(usize, usize)],
    room: f32,
    width: impl Fn(&str) -> f32,
) -> Vec<Piece> {
    let b = bounds(name);
    let n = b.len() - 1;
    let unit = |i: usize| &name[b[i]..b[i + 1]];
    // A byte offset to the cluster it is in (`down`) or the first one after it (`up`).
    let down = |byte: usize| b.partition_point(|&x| x <= byte).saturating_sub(1);
    let up = |byte: usize| b.partition_point(|&x| x < byte);
    let hits: Vec<(usize, usize)> = hits
        .iter()
        .filter(|&&(a, z)| a < z && z <= name.len())
        .map(|&(a, z)| (down(a), up(z)))
        .collect();
    let mut sum = Vec::with_capacity(n + 1);
    sum.push(0.0f32);
    for i in 0..n {
        sum.push(sum[i] + width(unit(i)));
    }
    let cut = width(CUT);
    let ext = (0..n)
        .rev()
        .find(|&i| unit(i) == ".")
        .filter(|&i| i > 0)
        .map_or(0, |i| n - i);
    // Start from the name's own average width, then shorten until the cut fits.
    let mut max = first_try(n, sum[n], room);
    let kept = loop {
        let m = max.max(5);
        let kept = if n <= m {
            vec![(0, n)]
        } else {
            plan(n, ext, hits.first().copied(), m)
        };
        let w: f32 = kept.iter().map(|&(a, z)| sum[z] - sum[a]).sum::<f32>()
            + cut * kept.len().saturating_sub(1) as f32;
        if w <= room || max <= 5 {
            break kept;
        }
        max -= 1;
    };

    let hits: Vec<(usize, usize)> = hits.iter().map(|&(a, z)| (b[a], b[z])).collect();
    let mut out: Vec<Piece> = Vec::new();
    for (k, &(from, to)) in kept.iter().enumerate() {
        if k > 0 {
            out.push(Piece {
                text: CUT.into(),
                hit: false,
            });
        }
        split(name, b[from], b[to], &hits, &mut out);
    }
    out
}

/// Which cluster ranges of a name of `n` clusters, longer than `max`, stay, in order; an
/// ellipsis goes between each two. Their lengths plus the ellipses add up to `max`. `ext` is
/// the length of the extension with its dot (0 for none), `hit` the first match.
fn plan(n: usize, ext: usize, hit: Option<(usize, usize)>, max: usize) -> Vec<(usize, usize)> {
    // The end that stays: the extension at least, a third of the room when that is more,
    // never more than half.
    let tail = ext.max(max / 3).min(max / 2);
    let two = |t: usize| vec![(0, max - 1 - (n - t)), (t, n)];
    let t = n - tail;
    let Some((a, b)) = hit else {
        return two(t);
    };
    if b <= max - 1 - tail || a >= t {
        return two(t);
    }
    // The match is in the cut middle. Start the end piece just before the match when that
    // still leaves a start of four characters.
    let t2 = a.saturating_sub(2);
    if n - t2 + 1 + 4 <= max {
        return two(t2);
    }
    // Otherwise three pieces: a short start, the match, the end. The middle piece keeps one
    // character before the match only when the whole match still fits after it.
    let head = 4;
    let room = max.saturating_sub(head + tail + 2);
    if room == 0 || a <= head {
        return two(t);
    }
    let before = usize::from(room > b - a);
    let from = (a - before).max(head + 1);
    let to = (from + room).min(t);
    vec![(0, head), (from, to), (t, n)]
}

/// `line`, of a file's text, cut to fit `room` as measured by `width`, `hits` marked as in
/// `name_in`. The end is cut, and the start too where the first match would not show otherwise:
/// then a third of the room at most is before it.
pub fn line_in(
    line: &str,
    hits: &[(usize, usize)],
    room: f32,
    width: impl Fn(&str) -> f32,
) -> Vec<Piece> {
    let room = room.max(0.0);
    let b = bounds(line);
    let n = b.len() - 1;
    let mut sum = Vec::with_capacity(n + 1);
    sum.push(0.0f32);
    for (i, g) in line.graphemes(true).enumerate() {
        sum.push(sum[i] + width(g));
    }
    let cut = width(CUT);
    let hits: Vec<(usize, usize)> = hits
        .iter()
        .filter(|&&(a, z)| a < z && z <= line.len())
        .map(|&hit| widened(line, hit))
        .collect();
    let mut from = 0;
    if let Some(&(a, z)) = hits.first() {
        let at = |byte: usize| b.partition_point(|&x| x < byte);
        let (a, z) = (at(a), at(z));
        if sum[n] > room && sum[z] + cut > room {
            let far = sum.partition_point(|&s| s < sum[a] - room / 3.0);
            // Nor less than fills the room to the line's end.
            let far = far.min(sum.partition_point(|&s| s < sum[n] + cut - room));
            let word = (far..=a).find(|&i| i > 0 && line[..b[i]].ends_with(' '));
            from = word.unwrap_or(far);
        }
    }
    let end = sum[from] + room - if from > 0 { cut } else { 0.0 };
    let to = match sum[n] <= end {
        true => n,
        false => sum.partition_point(|&s| s <= end - cut).max(from + 2) - 1,
    };
    let dots = || Piece {
        text: CUT.into(),
        hit: false,
    };
    let mut out = Vec::with_capacity(2 * hits.len() + 3);
    out.extend((from > 0).then(dots));
    split(line, b[from], b[to], &hits, &mut out);
    out.extend((to < n).then(dots));
    out
}

/// `folder` in at most `max` grapheme clusters.
#[cfg(test)]
pub fn folder(folder: &str, max: usize) -> String {
    folder_in(folder, max as f32, |_| 1.0)
}

/// `folder` cut to fit `room` as measured by `width` (of one grapheme cluster, and of the
/// ellipsis): its last folder, and before the ellipsis the folders from the top down, as many
/// as fit whole. Room that the next one down is too long for goes to those above the last.
/// A last folder that does not fit by itself keeps its end, one cluster at least.
pub fn folder_in(folder: &str, room: f32, width: impl Fn(&str) -> f32) -> String {
    let wide = |s: &str| s.graphemes(true).map(&width).sum::<f32>();
    if wide(folder) <= room {
        return folder.to_string();
    }
    // A folder shown from home ("Pictures/2026") has no root to tell its kind by.
    let network = folder.starts_with("\\\\");
    let sep = if network || (folder.contains('\\') && !folder.contains('/')) {
        '\\'
    } else {
        '/'
    };
    // The separators between two folders: not those of a root ("/", "\\\\"), nor one at the end.
    let root = if network { 2 } else { 1 };
    let seps: Vec<usize> = folder
        .match_indices(sep)
        .map(|(i, _)| i)
        .filter(|&i| i >= root && i + 1 < folder.len())
        .collect();
    let cut = width(CUT);
    if let Some((&last, above)) = seps.split_last() {
        let mut left = room - cut - wide(&folder[last..]);
        if left >= 0.0 {
            // `folder[..head]` and `folder[tail..]` stay.
            let (mut head, mut tail) = (0, last);
            for &i in above {
                let more = wide(&folder[head..=i]);
                if more > left {
                    break;
                }
                left -= more;
                head = i + 1;
            }
            for &i in above.iter().rev().take_while(|&&i| i > head) {
                let more = wide(&folder[i..tail]);
                if more > left {
                    break;
                }
                left -= more;
                tail = i;
            }
            return format!("{}{CUT}{}", &folder[..head], &folder[tail..]);
        }
    }
    let units: Vec<&str> = folder.graphemes(true).collect();
    let (mut left, mut from) = (room - cut, units.len());
    while from > 0 && width(units[from - 1]) <= left {
        from -= 1;
        left -= width(units[from]);
    }
    let from = from.min(units.len().saturating_sub(1));
    format!("{CUT}{}", units[from..].concat())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_segmentation::UnicodeSegmentation;

    fn text(p: &[Piece]) -> String {
        p.iter().map(|p| p.text.as_str()).collect()
    }

    fn marked(p: &[Piece]) -> String {
        p.iter()
            .map(|p| {
                if p.hit {
                    format!("[{}]", p.text)
                } else {
                    p.text.clone()
                }
            })
            .collect()
    }

    fn hit(name: &str, word: &str) -> Vec<(usize, usize)> {
        let a = name.to_lowercase().find(word).unwrap();
        vec![(a, a + word.len())]
    }

    #[test]
    fn a_line_of_text_is_cut_around_its_first_match() {
        let l = "The tenant's indemnity ends with this agreement, not the indemnity of others.";
        let line = |word: &str, room: usize| {
            let p = line_in(l, &hit(l, word), room as f32, |_| 1.0);
            let n = text(&p).chars().count();
            assert!(n <= room && (n == l.len() || n + 12 > room), "{room}: {n}");
            marked(&p)
        };
        assert_eq!(line("tenant", 200), l.replace("tenant", "[tenant]"));
        assert_eq!(line("indemnity", 32), "The tenant's [indemnity] ends wit…");
        assert_eq!(line("agreement", 32), "…with this [agreement], not the i…");
        assert_eq!(line("others", 32), "…not the indemnity of [others].");
        // No room for the word: as much of it as there is.
        assert_eq!(line("indemnity", 8), "…[indemn]…");
        assert_eq!(marked(&line_in("", &[], 9.0, |_| 1.0)), "");
        assert_eq!(marked(&line_in("ab", &[(0, 2)], 0.0, |_| 1.0)), "[a]…");
        assert_eq!(marked(&line_in("a", &[(0, 1)], 0.0, |_| 1.0)), "[a]");
        assert_eq!(marked(&line_in("a bc", &[(2, 4)], -9.0, |_| 1.0)), "…[b]…");
    }

    #[test]
    fn a_name_that_fits_is_whole() {
        let n = "tsconfig.json";
        assert_eq!(marked(&name(n, &hit(n, "config"), 40)), "ts[config].json");
        assert_eq!(text(&name(n, &[], 13)), n);
    }

    #[test]
    fn a_long_name_keeps_start_match_and_extension() {
        let n = "quarterly-report-final-reviewed-by-dana-and-tom-(copy 2).xlsx";
        let p = name(n, &hit(n, "report"), 34);
        assert_eq!(text(&p).chars().count(), 34);
        assert_eq!(marked(&p), "quarterly-[report]-final…opy 2).xlsx");
    }

    #[test]
    fn a_match_near_the_end_moves_the_cut_before_it() {
        let n = "4f9a2c07b1d6e4f0a9c3355e81b-report.json";
        let p = name(n, &hit(n, "report"), 24);
        assert_eq!(text(&p).chars().count(), 24);
        assert!(marked(&p).ends_with("[report].json"), "{}", marked(&p));
        assert!(text(&p).starts_with("4f9a"));
    }

    #[test]
    fn a_match_in_the_middle_of_a_very_long_name_stays() {
        let n = format!("{}needle{}.txt", "a".repeat(60), "b".repeat(60));
        let p = name(&n, &hit(&n, "needle"), 30);
        assert_eq!(text(&p).chars().count(), 30);
        assert!(marked(&p).contains("[needle]"), "{}", marked(&p));
        assert!(text(&p).starts_with("aaaa…") && text(&p).ends_with(".txt"));
    }

    #[test]
    fn a_match_that_just_fits_between_the_cuts_stays_whole() {
        let n = format!("{}needle{}.txt", "a".repeat(60), "b".repeat(60));
        // 17 leaves the middle piece exactly the six characters of the match.
        let p = name(&n, &hit(&n, "needle"), 17);
        assert_eq!(text(&p).chars().count(), 17);
        assert_eq!(marked(&p), "aaaa…[needle]…b.txt");
        // With room to spare, one character before the match stays too.
        let p = name(&n, &hit(&n, "needle"), 19);
        assert_eq!(marked(&p), "aaaa…a[needle]…bb.txt");
    }

    #[test]
    fn names_cut_on_characters_not_bytes() {
        let n = "דוח-רבעוני-report-ספטמבר-ארוך-מאוד-מאוד.pdf";
        let p = name(n, &hit(n, "report"), 20);
        assert_eq!(text(&p).chars().count(), 20);
        assert!(marked(&p).contains("[report]"));
    }

    #[test]
    fn folders_keep_the_top_ones_and_the_last() {
        let f = "C:\\Users\\ada\\Documents\\finance\\2026\\Q3\\board-pack";
        for (room, want) in [
            (60, f),
            (43, "C:\\Users\\ada\\Documents\\finance\\…\\board-pack"),
            (35, "C:\\Users\\ada\\Documents\\…\\board-pack"),
            (25, "C:\\Users\\ada\\…\\board-pack"),
            (15, "C:\\…\\board-pack"),
            (12, "…\\board-pack"),
            (6, "…-pack"),
            (0, "…k"),
        ] {
            assert_eq!(folder(f, room), want, "in {room}");
        }
        let unix = "/home/ada/src/tidepool/out/debug/build";
        assert_eq!(folder(unix, 24), "/home/ada/src/…/build");
        assert_eq!(folder(unix, 13), "/home/…/build");
        assert_eq!(folder(unix, 12), "…/build");
        assert_eq!(folder("Documents/Reports/2026/May", 18), "Documents/…/May");
        // One folder has nothing to leave out but its own start.
        assert_eq!(folder("/photographs", 6), "…raphs");
    }

    #[test]
    fn room_a_long_folder_leaves_goes_to_those_above_the_last() {
        let f = "/srv/quarterly-reports-of-the-whole-company/2026/May/drafts";
        assert_eq!(folder(f, 30), "/srv/…/2026/May/drafts");
        assert_eq!(folder(f, 18), "/srv/…/May/drafts");
        assert_eq!(folder(f, 16), "/srv/…/drafts");
    }

    #[test]
    fn network_folders_keep_their_server() {
        let f = "\\\\vault\\projects\\clients\\northwind\\handover\\archive\\2019\\reports";
        assert_eq!(folder(f, 34), "\\\\vault\\projects\\clients\\…\\reports");
        assert_eq!(folder(f, 17), "\\\\vault\\…\\reports");
    }

    #[test]
    fn a_cut_folder_fits_and_leaves_something_out() {
        for f in [
            "/a/b/c/d",
            "a/b/c/d/",
            "\\\\s\\t\\u\\v",
            "C:\\long name\\x\\y",
            "//a//b//c",
        ] {
            for room in 2..f.len() {
                let cut = folder(f, room);
                assert!(cut.chars().count() <= room, "{cut} in {room}");
                let (head, tail) = cut.split_once('…').unwrap();
                assert!(f.starts_with(head) && f.ends_with(tail), "{cut}");
                assert!(head.len() + tail.len() < f.len(), "{cut}");
            }
        }
    }

    /// A name that fits is answered without cutting anything, and as the cutting would: at
    /// every room, to the bit around the name's exact width, where the roundings show.
    #[test]
    fn a_name_that_fits_comes_out_as_the_cutting_leaves_it() {
        // As `sans_em` of the window: widths that do not add up exactly, none for marks.
        let em = |c: char| match c {
            'i' | 'l' | '.' => 0.276,
            ' '..='~' => 0.6 - (c as u32 % 7) as f32 * 0.013,
            '\u{300}'..='\u{36f}' | '\u{5b0}'..='\u{5c7}' | '\u{200d}' | '\u{fe0f}' => 0.0,
            '\u{4e00}'..='\u{9fff}' => 1.0,
            '\u{1f000}'..='\u{1faff}' => 1.25,
            _ => 0.65,
        };
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let names = [
            String::new(),
            "a".into(),
            "...".into(),
            "tsconfig.json".into(),
            "QUARTERLY-BOARD-MEETING-MINUTES-APPROVED-BY-THE-COMMITTEE-final.docx".into(),
            "דוח-רבעוני-של-ועדת-הביקורת-סופי-final.pdf".into(),
            "\u{5e9}\u{5b8}\u{5c1}\u{5dc}\u{5d5}\u{5b9}\u{5dd} עולם.txt".into(),
            "e\u{301}te\u{301}-re\u{301}sume\u{301}.odt".into(),
            "\u{301}\u{302}\u{303}".into(),
            "四半期取締役会議事録監査委員会承認済み署名入り最終版final.txt".into(),
            format!("{}.png", family.repeat(7)),
            format!("{}\u{915}\u{93f}\u{924}\u{93e}\u{92c}.pdf", "x".repeat(300)),
        ];
        for size in [12.0f32, 14.0, 15.4] {
            let width = |s: &str| s.chars().map(em).sum::<f32>() * size;
            for n in &names {
                let whole: f32 = n.graphemes(true).map(width).fold(0.0, |a, w| a + w);
                let near = (0..40).flat_map(|i| {
                    [whole.to_bits().saturating_sub(i), whole.to_bits() + i].map(f32::from_bits)
                });
                let rooms = (0..80).map(|i| whole * i as f32 / 40.0);
                // Matches as a search makes them, and overlapping, out of order, inside a
                // cluster, touching each other, empty and past the end.
                let len = n.len();
                let hits: [&[(usize, usize)]; 6] = [
                    &[],
                    &[(0, len.min(3))],
                    &[(len / 3, len / 2), (len / 2, len)],
                    &[(len / 2, len), (1, len / 2 + 1), (2, 3)],
                    &[(4, 4), (3, 2), (0, len + 1), (len.saturating_sub(1), len)],
                    &[(1, 2), (5, 6), (6, 7), (9, 11)],
                ];
                for room in near.chain(rooms).chain([-3.0, 0.0, 1.0, 40.0, 320.0]) {
                    for hits in hits {
                        let cut = cut_in(n, hits, room, width);
                        assert_eq!(name_in(n, hits, room, width), cut, "{n:?} in {room}");
                    }
                    let cut = cut_in(n, &[], room, width);
                    if fits(n, room, width) {
                        assert_eq!(text(&cut), *n, "in {room}");
                    } else {
                        assert_ne!(text(&cut), *n, "in {room}");
                    }
                }
            }
        }
    }

    /// Every piece but the ellipses is made of whole clusters of `whole`.
    fn whole_clusters(whole: &str, p: &[Piece]) {
        let all: Vec<&str> = whole.graphemes(true).collect();
        for piece in p.iter().filter(|p| p.text != CUT) {
            for g in piece.text.graphemes(true) {
                assert!(
                    all.contains(&g),
                    "{g:?} is not a cluster of {whole:?}: {p:?}"
                );
            }
            let first = piece.text.chars().next().unwrap();
            assert!(
                !matches!(first as u32, 0x200d | 0x300..=0x36f | 0x5b0..=0x5c7 | 0xfe0f),
                "{p:?}"
            );
        }
    }

    #[test]
    fn names_cut_between_clusters() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let flags = "\u{1f1fa}\u{1f1f8}\u{1f1e6}\u{1f1fa}";
        let accents = "e\u{301}e\u{301}e\u{301}";
        let niqqud = "\u{5e9}\u{5b8}\u{5c1}\u{5dc}\u{5d5}\u{5b9}\u{5dd}";
        for n in [
            format!("{}.txt", family.repeat(12)),
            format!("{}report{}.pdf", flags.repeat(8), flags.repeat(8)),
            format!(
                "{}-{}-{}.md",
                accents.repeat(6),
                "x".repeat(20),
                accents.repeat(6)
            ),
            format!("{niqqud}-{niqqud}-report-{niqqud}-{niqqud}.pdf"),
        ] {
            let hits = n
                .find("report")
                .map(|a| vec![(a, a + 6)])
                .unwrap_or_default();
            for max in 5..n.graphemes(true).count() {
                let p = name(&n, &hits, max);
                assert_eq!(text(&p).graphemes(true).count(), max, "{n} at {max}");
                whole_clusters(&n, &p);
            }
        }
    }

    #[test]
    fn a_match_inside_a_cluster_widens_to_the_whole_cluster() {
        // The query "कित" ends before the vowel sign of "ता".
        let n = "\u{915}\u{93f}\u{924}\u{93e}\u{92c}.pdf";
        let p = name(n, &[(0, 9)], 40);
        assert_eq!(marked(&p), "[\u{915}\u{93f}\u{924}\u{93e}]\u{92c}.pdf");
    }

    #[test]
    fn a_name_fits_by_the_width_it_is_given() {
        // Wide clusters count for more: the cut fits the room, and as much as fits stays.
        let wide = |g: &str| if g.is_ascii() { 1.0 } else { 2.0 };
        let n = format!("{}-final.txt", "\u{56db}".repeat(40));
        let p = name_in(&n, &[], 30.0, wide);
        let used: f32 = p
            .iter()
            .map(|p| p.text.graphemes(true).map(wide).sum::<f32>())
            .sum();
        // One cluster more would not fit (a cut moves by one cluster, two wide at most, at
        // either end).
        assert!(used <= 30.0 && used > 30.0 - 4.0, "{used}: {}", text(&p));
        assert!(text(&p).starts_with('\u{56db}') && text(&p).ends_with(".txt"));
        // Counting clusters, it is the same as `name`.
        let n = "quarterly-report-final-reviewed-by-dana-and-tom-(copy 2).xlsx";
        for max in 0..70 {
            assert_eq!(name_in(n, &[], max as f32, |_| 1.0), name(n, &[], max));
        }
    }

    #[test]
    fn folders_fit_by_the_width_they_are_given() {
        let wide = |g: &str| if g.is_ascii() { 0.5 } else { 1.0 };
        let f = "/home/tanaka/ドキュメント/プロジェクト/2026年度/設計資料/顧客向け提案書/最終版";
        let width = |s: &str| s.graphemes(true).map(wide).sum::<f32>();
        assert_eq!(folder_in(f, 100.0, wide), f);
        for room in [8.0, 12.0, 20.0, 30.0] {
            let cut = folder_in(f, room, wide);
            assert!(width(&cut) <= room, "{cut} in {room}");
            assert!(cut.contains('…') && cut.ends_with("最終版"), "{cut}");
        }
        assert_eq!(
            folder_in(f, 20.0, wide),
            "/home/tanaka/ドキュメント/…/最終版"
        );
        // Never half an emoji sequence.
        let f = format!(
            "/home/ada/{}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}".repeat(9)
        );
        let cut = folder(&f, 6);
        assert_eq!(cut.graphemes(true).count(), 6, "{cut}");
    }
}
