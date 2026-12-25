//! What changed between two frames (dizzy-spell patch).
//!
//! Upstream compared two frames' primitives by their place in the list, so one more quad (a row
//! under the pointer) or one more layer (a menu) made everything after it count as changed.
//! Here the lists are lined up first: a primitive that is in both frames, in the same order, is
//! unchanged wherever it sits in the list. That is enough for a partial redraw to be right,
//! since the unchanged primitives over any pixel outside the damage are the same ones in the
//! same order.
use crate::core::Rectangle;

/// How far ahead to look for the place where two lists agree again.
const REACH: usize = 16;

/// Lines `previous` up with `current`: `both` gets each pair for which `same` holds, in order,
/// and `one` every item left without a partner.
pub fn align<'a, T>(
    previous: &'a [T],
    current: &'a [T],
    same: impl Fn(&T, &T) -> bool,
    mut both: impl FnMut(&'a T, &'a T),
    mut one: impl FnMut(&'a T),
) {
    let (mut a, mut b) = (previous, current);

    while let (Some(first_a), Some(first_b)) = (a.first(), b.first()) {
        if same(first_a, first_b) {
            both(first_a, first_b);
            (a, b) = (&a[1..], &b[1..]);
            continue;
        }

        let agrees = |i: usize, j: usize| match (a.get(i), b.get(j)) {
            (Some(a), Some(b)) => same(a, b),
            _ => false,
        };

        let (skip_a, skip_b) = (1..=REACH)
            .find_map(|k| {
                [(k, k), (0, k), (k, 0)]
                    .into_iter()
                    .find(|(i, j)| agrees(*i, *j))
            })
            .unwrap_or((1, 1));

        a[..skip_a].iter().for_each(&mut one);
        b[..skip_b].iter().for_each(&mut one);
        (a, b) = (&a[skip_a..], &b[skip_b..]);
    }

    a.iter().chain(b).for_each(one);
}

/// Joins regions where drawing them together costs little more than drawing them apart, and
/// cuts them to `bounds`.
///
/// Upstream sorted the regions by distance from the corner and joined only neighbours in that
/// order, which left a scrolled list in over a hundred pieces, many of them overlapping.
pub fn group(damage: Vec<Rectangle>, bounds: Rectangle) -> Vec<Rectangle> {
    // What another region costs beyond its own area, in logical pixels: each one goes through
    // every layer again.
    const REGION_COST: f32 = 20_000.0;

    let mut regions: Vec<Rectangle> = Vec::new();

    for region in damage {
        let Some(mut region) = region.intersection(&bounds) else {
            continue;
        };

        // A region that grew may now be worth joining with one it was not before.
        while let Some(i) = regions.iter().position(|other| {
            other.union(&region).area() - other.area() - region.area()
                <= REGION_COST
        }) {
            region = regions.swap_remove(i).union(&region);
        }

        regions.push(region);
    }

    regions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aligned(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
        let (mut pairs, mut alone) = (vec![], vec![]);
        align(
            a,
            b,
            |a, b| a == b,
            |a, _| pairs.push(*a),
            |x| alone.push(*x),
        );
        (pairs, alone)
    }

    #[test]
    fn an_item_put_in_or_taken_out_leaves_the_rest_unchanged() {
        assert_eq!(aligned(&[1, 2, 3], &[1, 9, 2, 3]).1, [9]);
        assert_eq!(aligned(&[1, 9, 2, 3], &[1, 2, 3]).1, [9]);
        assert_eq!(aligned(&[1, 8, 2, 3, 4], &[1, 2, 3, 9, 4]).1, [8, 9]);
        assert_eq!(aligned(&[1, 2, 3], &[1, 7, 3]).1, [2, 7]);
        assert_eq!(aligned(&[], &[1, 2]).1, [1, 2]);
        assert_eq!(aligned(&[1, 2], &[]).1, [1, 2]);
    }

    #[test]
    fn every_item_is_paired_in_order_or_alone() {
        let mut seed = 7u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % n
        };

        for _ in 0..2000 {
            let a: Vec<u32> = (0..next(40)).map(|_| next(12)).collect();
            let b: Vec<u32> = (0..next(40)).map(|_| next(12)).collect();
            let (pairs, alone) = aligned(&a, &b);
            assert_eq!(pairs.len() * 2 + alone.len(), a.len() + b.len());

            for list in [&a, &b] {
                let mut rest = list.iter();
                assert!(pairs.iter().all(|p| rest.any(|x| x == p)));
            }
        }
    }

    #[test]
    fn grouped_regions_cover_the_damage() {
        let window = Rectangle::with_size(crate::core::Size::new(800.0, 600.0));
        let damage: Vec<Rectangle> = (0..40)
            .map(|i| Rectangle {
                x: (i * 97 % 750) as f32,
                y: (i * 61 % 640) as f32,
                width: 60.0,
                height: 17.0,
            })
            .collect();
        let regions = group(damage.clone(), window);

        for region in damage.iter().filter_map(|d| d.intersection(&window)) {
            assert!(regions.iter().any(|r| region.is_within(r)));
        }
    }
}
