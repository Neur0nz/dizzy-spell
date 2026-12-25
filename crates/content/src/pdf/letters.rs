//! The letters a glyph stands for, where a PDF gives them in a form no one types.
//!
//! Unicode has characters for how some letters look where they stand: `\u{FB01}`, the two
//! letters "fi" joined, or a form of each Arabic letter for the start, middle and end of a word.
//! LaTeX's fonts name their joined letters so, and Chrome its Arabic ones. Someone searching types
//! the letters.

use super::rtl;

/// `text` as a glyph's text is kept: in plain letters, and several right-to-left ones from
/// left to right, as the glyphs around it come, because the line will be turned as a whole.
/// `None` when it is that already.
pub(super) fn plain(text: &str) -> Option<String> {
    let several = text.chars().nth(1).is_some();
    if !text.chars().any(|c| form(c).is_some() || several && rtl(c)) {
        return None;
    }
    let mut out = String::new();
    for c in text.chars() {
        match form(c) {
            Some(letters) => out.push_str(letters),
            None => out.push(c),
        }
    }
    if out.chars().any(rtl) {
        out = out.chars().rev().collect();
    }
    Some(out)
}

/// The letters `c` is a form of.
fn form(c: char) -> Option<&'static str> {
    let c = c as u32;
    if c < FORMS[0].0 {
        return None;
    }
    let at = FORMS.partition_point(|f| f.0 <= c) - 1;
    let (first, count, letters) = FORMS[at];
    (c - first < count).then_some(letters)
}

/// Unicode's compatibility forms of Latin, Armenian, Hebrew and Arabic letters: the first of a
/// run, how many there are, and the letters they are forms of (its NFKC, without Hebrew's
/// points). The hundreds of its joined Arabic pairs and words (U+FBEA to U+FDFF) are left out.
const FORMS: &[(u32, u32, &str)] = &[
    (0xFB00, 1, "ff"),
    (0xFB01, 1, "fi"),
    (0xFB02, 1, "fl"),
    (0xFB03, 1, "ffi"),
    (0xFB04, 1, "ffl"),
    (0xFB05, 2, "st"),
    (0xFB13, 1, "\u{574}\u{576}"),
    (0xFB14, 1, "\u{574}\u{565}"),
    (0xFB15, 1, "\u{574}\u{56B}"),
    (0xFB16, 1, "\u{57E}\u{576}"),
    (0xFB17, 1, "\u{574}\u{56D}"),
    (0xFB1D, 1, "\u{5D9}"),
    (0xFB1E, 1, ""),
    (0xFB1F, 1, "\u{5F2}"),
    (0xFB20, 1, "\u{5E2}"),
    (0xFB21, 1, "\u{5D0}"),
    (0xFB22, 1, "\u{5D3}"),
    (0xFB23, 1, "\u{5D4}"),
    (0xFB24, 1, "\u{5DB}"),
    (0xFB25, 1, "\u{5DC}"),
    (0xFB26, 1, "\u{5DD}"),
    (0xFB27, 1, "\u{5E8}"),
    (0xFB28, 1, "\u{5EA}"),
    (0xFB29, 1, "+"),
    (0xFB2A, 4, "\u{5E9}"),
    (0xFB2E, 3, "\u{5D0}"),
    (0xFB31, 1, "\u{5D1}"),
    (0xFB32, 1, "\u{5D2}"),
    (0xFB33, 1, "\u{5D3}"),
    (0xFB34, 1, "\u{5D4}"),
    (0xFB35, 1, "\u{5D5}"),
    (0xFB36, 1, "\u{5D6}"),
    (0xFB38, 1, "\u{5D8}"),
    (0xFB39, 1, "\u{5D9}"),
    (0xFB3A, 1, "\u{5DA}"),
    (0xFB3B, 1, "\u{5DB}"),
    (0xFB3C, 1, "\u{5DC}"),
    (0xFB3E, 1, "\u{5DE}"),
    (0xFB40, 1, "\u{5E0}"),
    (0xFB41, 1, "\u{5E1}"),
    (0xFB43, 1, "\u{5E3}"),
    (0xFB44, 1, "\u{5E4}"),
    (0xFB46, 1, "\u{5E6}"),
    (0xFB47, 1, "\u{5E7}"),
    (0xFB48, 1, "\u{5E8}"),
    (0xFB49, 1, "\u{5E9}"),
    (0xFB4A, 1, "\u{5EA}"),
    (0xFB4B, 1, "\u{5D5}"),
    (0xFB4C, 1, "\u{5D1}"),
    (0xFB4D, 1, "\u{5DB}"),
    (0xFB4E, 1, "\u{5E4}"),
    (0xFB4F, 1, "\u{5D0}\u{5DC}"),
    (0xFB50, 2, "\u{671}"),
    (0xFB52, 4, "\u{67B}"),
    (0xFB56, 4, "\u{67E}"),
    (0xFB5A, 4, "\u{680}"),
    (0xFB5E, 4, "\u{67A}"),
    (0xFB62, 4, "\u{67F}"),
    (0xFB66, 4, "\u{679}"),
    (0xFB6A, 4, "\u{6A4}"),
    (0xFB6E, 4, "\u{6A6}"),
    (0xFB72, 4, "\u{684}"),
    (0xFB76, 4, "\u{683}"),
    (0xFB7A, 4, "\u{686}"),
    (0xFB7E, 4, "\u{687}"),
    (0xFB82, 2, "\u{68D}"),
    (0xFB84, 2, "\u{68C}"),
    (0xFB86, 2, "\u{68E}"),
    (0xFB88, 2, "\u{688}"),
    (0xFB8A, 2, "\u{698}"),
    (0xFB8C, 2, "\u{691}"),
    (0xFB8E, 4, "\u{6A9}"),
    (0xFB92, 4, "\u{6AF}"),
    (0xFB96, 4, "\u{6B3}"),
    (0xFB9A, 4, "\u{6B1}"),
    (0xFB9E, 2, "\u{6BA}"),
    (0xFBA0, 4, "\u{6BB}"),
    (0xFBA4, 2, "\u{6C0}"),
    (0xFBA6, 4, "\u{6C1}"),
    (0xFBAA, 4, "\u{6BE}"),
    (0xFBAE, 2, "\u{6D2}"),
    (0xFBB0, 2, "\u{6D3}"),
    (0xFBD3, 4, "\u{6AD}"),
    (0xFBD7, 2, "\u{6C7}"),
    (0xFBD9, 2, "\u{6C6}"),
    (0xFBDB, 2, "\u{6C8}"),
    (0xFBDD, 1, "\u{6C7}\u{674}"),
    (0xFBDE, 2, "\u{6CB}"),
    (0xFBE0, 2, "\u{6C5}"),
    (0xFBE2, 2, "\u{6C9}"),
    (0xFBE4, 4, "\u{6D0}"),
    (0xFBE8, 2, "\u{649}"),
    (0xFBFC, 4, "\u{6CC}"),
    (0xFE70, 1, "\u{64B}"),
    (0xFE71, 1, "\u{640}\u{64B}"),
    (0xFE72, 1, "\u{64C}"),
    (0xFE74, 1, "\u{64D}"),
    (0xFE76, 1, "\u{64E}"),
    (0xFE77, 1, "\u{640}\u{64E}"),
    (0xFE78, 1, "\u{64F}"),
    (0xFE79, 1, "\u{640}\u{64F}"),
    (0xFE7A, 1, "\u{650}"),
    (0xFE7B, 1, "\u{640}\u{650}"),
    (0xFE7C, 1, "\u{651}"),
    (0xFE7D, 1, "\u{640}\u{651}"),
    (0xFE7E, 1, "\u{652}"),
    (0xFE7F, 1, "\u{640}\u{652}"),
    (0xFE80, 1, "\u{621}"),
    (0xFE81, 2, "\u{622}"),
    (0xFE83, 2, "\u{623}"),
    (0xFE85, 2, "\u{624}"),
    (0xFE87, 2, "\u{625}"),
    (0xFE89, 4, "\u{626}"),
    (0xFE8D, 2, "\u{627}"),
    (0xFE8F, 4, "\u{628}"),
    (0xFE93, 2, "\u{629}"),
    (0xFE95, 4, "\u{62A}"),
    (0xFE99, 4, "\u{62B}"),
    (0xFE9D, 4, "\u{62C}"),
    (0xFEA1, 4, "\u{62D}"),
    (0xFEA5, 4, "\u{62E}"),
    (0xFEA9, 2, "\u{62F}"),
    (0xFEAB, 2, "\u{630}"),
    (0xFEAD, 2, "\u{631}"),
    (0xFEAF, 2, "\u{632}"),
    (0xFEB1, 4, "\u{633}"),
    (0xFEB5, 4, "\u{634}"),
    (0xFEB9, 4, "\u{635}"),
    (0xFEBD, 4, "\u{636}"),
    (0xFEC1, 4, "\u{637}"),
    (0xFEC5, 4, "\u{638}"),
    (0xFEC9, 4, "\u{639}"),
    (0xFECD, 4, "\u{63A}"),
    (0xFED1, 4, "\u{641}"),
    (0xFED5, 4, "\u{642}"),
    (0xFED9, 4, "\u{643}"),
    (0xFEDD, 4, "\u{644}"),
    (0xFEE1, 4, "\u{645}"),
    (0xFEE5, 4, "\u{646}"),
    (0xFEE9, 4, "\u{647}"),
    (0xFEED, 2, "\u{648}"),
    (0xFEEF, 2, "\u{649}"),
    (0xFEF1, 4, "\u{64A}"),
    (0xFEF5, 2, "\u{644}\u{622}"),
    (0xFEF7, 2, "\u{644}\u{623}"),
    (0xFEF9, 2, "\u{644}\u{625}"),
    (0xFEFB, 2, "\u{644}\u{627}"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_become_letters_and_right_to_left_ones_come_from_the_left() {
        assert_eq!(plain("\u{FB01}").unwrap(), "fi");
        assert_eq!(plain("\u{FB2A}").unwrap(), "\u{5E9}");
        // Beh at the start of a word, and at its end.
        assert_eq!(plain("\u{FE91}").unwrap(), "\u{628}");
        assert_eq!(plain("\u{FE90}").unwrap(), "\u{628}");
        // Lam and alef joined, as a form and as two letters.
        assert_eq!(plain("\u{FEFB}").unwrap(), "\u{627}\u{644}");
        assert_eq!(plain("\u{644}\u{627}").unwrap(), "\u{627}\u{644}");
        for same in ["a", "fi", "\u{5E9}", "", "\u{FFFD}", "日本"] {
            assert_eq!(plain(same), None, "{same}");
        }
    }

    #[test]
    fn the_forms_are_in_order_and_apart() {
        assert!(FORMS.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
        assert_eq!(form('\u{FB07}'), None);
        assert_eq!(form('\u{FEFC}'), Some("\u{644}\u{627}"));
        assert_eq!(form('\u{FEFF}'), None);
        assert_eq!(form(char::MAX), None);
    }
}
