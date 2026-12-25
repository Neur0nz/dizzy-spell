//! The disk space window's treemap: every file beneath a folder as a box sized by its bytes,
//! down to about two pixels, the folders as frames around their files. `lay` places the boxes
//! and `Map::paint` fills them into one picture, so that the window draws a picture and a few
//! names however many files there are. Both take a while for a large folder: run them off the
//! interface thread.
//!
//! Boxes are placed in the screen's own pixels, so that the picture is sharp at any scale.
//! What is too small for a box of its own shows as its folder's fill: the kind that takes up
//! the most room in it.

use crate::tokens::{self, Rgba, Tokens};

/// How many kinds of file have a colour.
pub const KINDS: usize = 7;
/// The kind of a box that is not known yet: it gets its folder's main one.
const UNKNOWN: u8 = u8::MAX;
/// A box thinner than this in either direction, in pixels, is left to its folder's fill.
const THIN: f64 = 1.0;
/// As is one of fewer pixels than this.
const FEW: f64 = 2.4;
/// A folder of fewer pixels than this, or thinner than `NARROW`, is one box.
const OPENED: f64 = 24.0;
const NARROW: f64 = 4.0;
/// The size from which a folder has its name over it, in logical pixels, and how tall that is.
const TITLED: (f64, f64) = (58.0, 38.0);
pub const TITLE: f32 = 20.0;
/// The size from which a folder without a name has a line around it, in logical pixels.
const LINED: f64 = 10.0;
/// The size from which a file's box has its name in it, in logical pixels.
const NAMED: (f64, f64) = (62.0, 30.0);
/// Folders within folders are followed this far down.
const DEEPEST: u32 = 200;

/// What a treemap is laid out from.
pub trait Tree {
    type Folder: Copy + PartialEq;
    type Item: Copy + PartialEq;
    /// What `folder` holds, the largest first.
    fn kids(&self, folder: Self::Folder) -> Vec<Kid<Self::Folder, Self::Item>>;
    /// The name of an entry `kids` gave.
    fn name(&self, item: Self::Item) -> Option<String>;
}

/// An entry of a folder and what it takes up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Kid<F, I> {
    pub item: I,
    pub size: u64,
    pub what: What<F>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum What<F> {
    /// A file, of the kind with this number (below `KINDS`).
    File(u8),
    Folder(F),
}

/// The picture's size in pixels, and how many of them make a logical one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub width: u16,
    pub height: u16,
    pub scale: f32,
}

/// A box: a file, or a folder, which the boxes of what it holds lie in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile<F, I> {
    /// Its left, top, right and bottom edges, in pixels.
    pub edges: [u16; 4],
    /// The kind it is filled with; a folder's is the one that takes up the most room in it.
    pub kind: u8,
    pub size: u64,
    /// The size its edges are for: an older one where the boxes stayed (`Map::placed_as`).
    pub drawn: u64,
    /// `None` for the folder the map is of.
    pub item: Option<I>,
    pub folder: Option<F>,
    /// The tile of the folder it is in; its own for the first.
    pub up: u32,
    /// The tiles within it are those after it, up to this one.
    pub end: u32,
    pub frame: Frame,
}

/// What is around a folder's boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// Nothing: a file, a folder too small for it, or the folder the map is of.
    None,
    Line,
    /// A line, and its name above.
    Title,
}

/// A box's name, for the boxes with room for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub tile: u32,
    pub name: String,
}

/// A folder's boxes: the folder itself first, and each folder before what it holds.
#[derive(Debug, Clone)]
pub struct Map<F, I> {
    pub area: Area,
    pub tiles: Vec<Tile<F, I>>,
    pub labels: Vec<Label>,
}

/// The colours a map is painted in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub kinds: [Rgba; KINDS],
    /// The lines around folders.
    pub line: Rgba,
    /// Behind a folder's name.
    pub title: Rgba,
}

impl Look {
    pub fn of(t: &Tokens) -> Look {
        Look {
            kinds: t.kinds,
            line: if t.dark { t.ground } else { t.border_strong },
            title: if t.dark {
                t.surface_sunken
            } else {
                t.surface_raised
            },
        }
    }
}

impl Default for Look {
    fn default() -> Look {
        Look::of(&tokens::LIGHT)
    }
}

/// The treemap of what `root` holds; `None` once `stop` says so, asked at each folder.
pub fn lay<T: Tree>(
    tree: &T,
    root: T::Folder,
    area: Area,
    stop: &dyn Fn() -> bool,
) -> Option<Map<T::Folder, T::Item>> {
    let mut l = Lay {
        tree,
        stop,
        scale: f64::from(area.scale.max(0.25)),
        map: Map {
            area,
            tiles: Vec::new(),
            labels: Vec::new(),
        },
    };
    let all = Room {
        x: 0.0,
        y: 0.0,
        w: f64::from(area.width),
        h: f64::from(area.height),
    };
    l.map.tiles.push(Tile {
        edges: all.edges(),
        kind: UNKNOWN,
        size: 0,
        drawn: 0,
        item: None,
        folder: Some(root),
        up: 0,
        end: 1,
        frame: Frame::None,
    });
    l.open(0, root, all, 0)?;
    if l.map.tiles[0].kind == UNKNOWN {
        l.map.tiles[0].kind = (KINDS - 1) as u8;
    }
    Some(l.map)
}

#[derive(Debug, Clone, Copy)]
struct Room {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Room {
    fn edges(&self) -> [u16; 4] {
        [self.x, self.y, self.x + self.w, self.y + self.h].map(|v| v.round() as u16)
    }
}

struct Lay<'a, T: Tree> {
    tree: &'a T,
    stop: &'a dyn Fn() -> bool,
    scale: f64,
    map: Map<T::Folder, T::Item>,
}

/// The pixels each kind takes up.
type Areas = [f64; KINDS];

impl<T: Tree> Lay<'_, T> {
    /// Lay the contents of `folder` out in `room`, for the tile `at`, and give the tile the
    /// kind that takes up the most of it.
    fn open(&mut self, at: u32, folder: T::Folder, room: Room, depth: u32) -> Option<Areas> {
        if (self.stop)() {
            return None;
        }
        let kids = self.tree.kids(folder);
        let mut areas = [0.0; KINDS];
        let mut stopped = false;
        squarify(&kids, room, &mut |kid, r| {
            if r.w < THIN || r.h < THIN || r.w * r.h < FEW {
                // The rest are smaller still, but some may be of a better shape.
                return r.w * r.h > 0.4;
            }
            match self.place(at, kid, r, depth + 1) {
                Some(a) => {
                    for (sum, a) in areas.iter_mut().zip(a) {
                        *sum += a;
                    }
                }
                None => stopped = true,
            }
            !stopped
        });
        if stopped {
            return None;
        }
        let main = (0..KINDS)
            .max_by(|&a, &b| areas[a].total_cmp(&areas[b]).then(b.cmp(&a)))
            .filter(|&k| areas[k] > 0.0);
        if let Some(main) = main {
            let end = self.map.tiles.len();
            self.map.tiles[at as usize].kind = main as u8;
            for t in &mut self.map.tiles[at as usize + 1..end] {
                if t.kind == UNKNOWN {
                    t.kind = main as u8;
                }
            }
        }
        self.map.tiles[at as usize].end = self.map.tiles.len() as u32;
        Some(areas)
    }

    /// Place one entry's box, and what lies in it.
    fn place(
        &mut self,
        up: u32,
        kid: &Kid<T::Folder, T::Item>,
        r: Room,
        depth: u32,
    ) -> Option<Areas> {
        let mut areas = [0.0; KINDS];
        let edges = r.edges();
        if edges[0] >= edges[2] || edges[1] >= edges[3] {
            return Some(areas);
        }
        let at = self.map.tiles.len() as u32;
        let s = self.scale;
        let over = |least: (f64, f64)| r.w >= least.0 * s && r.h >= least.1 * s;
        let (kind, folder) = match kid.what {
            What::File(k) => (k.min(KINDS as u8 - 1), None),
            What::Folder(f) => (UNKNOWN, Some(f)),
        };
        let small = r.w < NARROW || r.h < NARROW || r.w * r.h < OPENED || depth > DEEPEST;
        let frame = match folder {
            Some(_) if small => Frame::None,
            Some(_) if over(TITLED) => Frame::Title,
            Some(_) if over((LINED, LINED)) => Frame::Line,
            _ => Frame::None,
        };
        self.map.tiles.push(Tile {
            edges,
            kind,
            size: kid.size,
            drawn: kid.size,
            item: Some(kid.item),
            folder,
            up,
            end: at + 1,
            frame,
        });
        if frame == Frame::Title || (folder.is_none() && over(NAMED)) {
            if let Some(name) = self.tree.name(kid.item) {
                self.map.labels.push(Label { tile: at, name });
            }
        }
        match folder {
            None => areas[kind as usize] = r.w * r.h,
            Some(f) if !small => {
                let line = line(self.map.area.scale) as f64;
                let title = f64::from(title(self.map.area.scale));
                let inner = match frame {
                    Frame::None => r,
                    _ => {
                        let top = if frame == Frame::Title {
                            line + title
                        } else {
                            line
                        };
                        // From the edges as they are drawn, so that the boxes touch the lines.
                        let [x0, y0, x1, y1] = edges.map(f64::from);
                        Room {
                            x: x0 + line,
                            y: y0 + top,
                            w: (x1 - x0 - 2.0 * line).max(0.0),
                            h: (y1 - y0 - top - line).max(0.0),
                        }
                    }
                };
                areas = self.open(at, f, inner, depth)?;
            }
            // Its kind is its folder's, which is not known yet.
            Some(_) => {}
        }
        Some(areas)
    }
}

/// The width of a folder's line, in pixels.
pub fn line(scale: f32) -> u16 {
    (scale.round() as u16).max(1)
}

/// The height of a folder's name, in pixels.
pub fn title(scale: f32) -> u16 {
    (TITLE * scale).round() as u16
}

/// Split `room` among `kids`, the largest first, in rows of boxes as close to square as they
/// go (Bruls, Huizing and van Wijk). `f` places each, and says whether to go on.
fn squarify<F, I>(kids: &[Kid<F, I>], mut room: Room, f: &mut dyn FnMut(&Kid<F, I>, Room) -> bool) {
    let total: f64 = kids.iter().map(|k| k.size as f64).sum();
    if total <= 0.0 {
        return;
    }
    let per_byte = room.w * room.h / total;
    let mut i = 0;
    while i < kids.len() {
        let side = room.w.min(room.h);
        let largest = kids[i].size as f64 * per_byte;
        if side < 0.5 || largest <= 0.0 {
            return;
        }
        // The row grows while its worst box gets no worse.
        let (mut sum, mut j, mut best) = (0.0, i, f64::MAX);
        while let Some(k) = kids.get(j) {
            let a = k.size as f64 * per_byte;
            if a <= 0.0 {
                break;
            }
            let next = sum + a;
            let worst =
                (side * side * largest / (next * next)).max(next * next / (side * side * a));
            if worst > best {
                break;
            }
            (best, sum) = (worst, next);
            j += 1;
        }
        let thick = sum / side;
        let wide = room.w >= room.h;
        let mut along = 0.0;
        for k in &kids[i..j] {
            let len = k.size as f64 * per_byte / thick;
            let r = if wide {
                Room {
                    x: room.x,
                    y: room.y + along,
                    w: thick,
                    h: len,
                }
            } else {
                Room {
                    x: room.x + along,
                    y: room.y,
                    w: len,
                    h: thick,
                }
            };
            if !f(k, r) {
                return;
            }
            along += len;
        }
        if wide {
            room.x += thick;
            room.w -= thick;
        } else {
            room.y += thick;
            room.h -= thick;
        }
        i = j;
    }
}

impl<F: Copy + PartialEq, I: Copy + PartialEq> Map<F, I> {
    /// The innermost box at this pixel.
    pub fn at(&self, x: u16, y: u16) -> Option<u32> {
        let holds = |i: u32| {
            let [l, t, r, b] = self.tiles[i as usize].edges;
            (l..r).contains(&x) && (t..b).contains(&y)
        };
        if self.tiles.is_empty() || !holds(0) {
            return None;
        }
        let mut at = 0;
        let mut next = 1;
        while next < self.tiles[at as usize].end {
            if holds(next) {
                at = next;
                next += 1;
            } else {
                next = self.tiles[next as usize].end;
            }
        }
        Some(at)
    }

    /// The box of a folder, if it has one.
    pub fn of_folder(&self, folder: F) -> Option<u32> {
        let i = self.tiles.iter().position(|t| t.folder == Some(folder))?;
        Some(i as u32)
    }

    /// The box of an entry, if it has one.
    pub fn of_item(&self, item: I) -> Option<u32> {
        let i = self.tiles.iter().position(|t| t.item == Some(item))?;
        Some(i as u32)
    }

    /// Whether `new`, a later map of the same folder, would look the same: the same boxes, none
    /// of them more than a hundredth larger or smaller than it is drawn. Then the picture
    /// stays, so that a file being written does not keep the boxes around it moving. Small
    /// changes add up, map after map, until the boxes are placed anew.
    pub fn looks_like<G, J>(&self, new: &Map<G, J>) -> bool {
        self.area == new.area
            && self.tiles.len() == new.tiles.len()
            && self.labels == new.labels
            && self.tiles.iter().zip(&new.tiles).all(|(a, b)| {
                a.end == b.end
                    && a.kind == b.kind
                    && a.frame == b.frame
                    && a.drawn.abs_diff(b.size) <= a.drawn / 100
            })
    }

    /// This map, its boxes where `drawn`'s are, which `looks_like` it: to go with the picture
    /// painted of that one.
    pub fn placed_as<G, J>(mut self, drawn: &Map<G, J>) -> Self {
        for (t, d) in self.tiles.iter_mut().zip(&drawn.tiles) {
            (t.edges, t.drawn) = (d.edges, d.drawn);
        }
        self
    }

    /// The boxes filled, four bytes a pixel (red, green, blue, alpha), a row after the other.
    /// Each is lit from its top left, so that it stands apart from its neighbours.
    pub fn paint(&self, look: &Look) -> Vec<u8> {
        let (w, h) = (self.area.width as usize, self.area.height as usize);
        let mut px = vec![0u8; w * h * 4];
        let rgb = |c: Rgba| [c.r, c.g, c.b].map(|v| v * 255.0);
        let kinds = look.kinds.map(rgb);
        let kind = |k: u8| kinds[(k as usize).min(KINDS - 1)];
        let (line, title) = (line(self.area.scale), title(self.area.scale));
        let mut flat = |[l, t, r, b]: [u16; 4], c: [f32; 3]| {
            let c = c.map(|v| v as u8);
            for y in t as usize..(b as usize).min(h) {
                let row = &mut px[(y * w + l as usize) * 4..(y * w + (r as usize).min(w)) * 4];
                row.as_chunks_mut().0.fill([c[0], c[1], c[2], 255]);
            }
        };
        let mut shaded = Vec::new();
        for (i, t) in self.tiles.iter().enumerate() {
            let [x0, y0, x1, y1] = t.edges;
            // A folder is drawn before what it holds, so its fill shows where nothing else is.
            let holds = t.folder.is_some() && (t.end as usize > i + 1 || i == 0);
            if !holds {
                shaded.push(i);
                continue;
            }
            // Flat boxes go first and shaded ones after: a folder never lies over a file.
            let fill = kind(t.kind).map(|v| v * FILL);
            if t.frame == Frame::None {
                flat(t.edges, fill);
                continue;
            }
            flat(t.edges, rgb(look.line));
            let mut top = y0 + line;
            if t.frame == Frame::Title {
                flat([x0 + line, top, x1 - line, top + title], rgb(look.title));
                top += title;
            }
            flat([x0 + line, top, x1 - line, y1 - line], fill);
        }
        for i in shaded {
            let t = &self.tiles[i];
            shade(&mut px, w, t.edges, kind(t.kind));
        }
        px
    }
}

/// How dark a folder's fill is beside its files.
const FILL: f32 = 0.88;

/// One box, a cushion lit from the top left: brightness falls off along each direction, and a
/// darker right and bottom edge parts it from the next.
fn shade(px: &mut [u8], width: usize, edges: [u16; 4], c: [f32; 3]) {
    let [x0, y0, x1, y1] = edges.map(|v| v as usize);
    let (bw, bh) = ((x1 - x0) as f32, (y1 - y0) as f32);
    let fall = |i: usize, len: f32| {
        let u = (i as f32 + 0.5) / len;
        1.05 - 0.17 * u * u
    };
    let edged = bw > 3.0 && bh > 3.0;
    let across: Vec<f32> = (0..x1 - x0)
        .map(|i| {
            let edge = if edged && i + 1 == x1 - x0 { EDGE } else { 1.0 };
            fall(i, bw) * edge
        })
        .collect();
    for y in y0..y1 {
        let mut down = fall(y - y0, bh);
        if edged && y + 1 == y1 {
            down *= EDGE;
        }
        let row = &mut px[(y * width + x0) * 4..(y * width + x1) * 4];
        for (p, k) in row.as_chunks_mut().0.iter_mut().zip(&across) {
            let k = (k * down).min(1.0);
            *p = [(c[0] * k) as u8, (c[1] * k) as u8, (c[2] * k) as u8, 255];
        }
    }
}

/// How dark a box's right and bottom edge is.
const EDGE: f32 = 0.8;

#[cfg(test)]
mod tests {
    use super::*;

    /// Folders by number, each a list of names, sizes, and a file's kind or a folder's number.
    struct Toy(Vec<Vec<(&'static str, u64, What<usize>)>>);

    impl Tree for Toy {
        type Folder = usize;
        type Item = (usize, usize);

        fn kids(&self, f: usize) -> Vec<Kid<usize, (usize, usize)>> {
            let mut v: Vec<_> = self.0[f]
                .iter()
                .enumerate()
                .map(|(i, &(_, size, what))| Kid {
                    item: (f, i),
                    size,
                    what,
                })
                .collect();
            v.sort_by_key(|k| std::cmp::Reverse(k.size));
            v
        }

        fn name(&self, (f, i): (usize, usize)) -> Option<String> {
            Some(self.0[f][i].0.into())
        }
    }

    const AREA: Area = Area {
        width: 600,
        height: 400,
        scale: 1.0,
    };

    fn toy() -> Toy {
        use What::{File, Folder};
        Toy(vec![
            vec![
                ("films", 600, Folder(1)),
                ("notes.txt", 300, File(3)),
                ("code", 100, Folder(2)),
                ("empty", 0, Folder(3)),
            ],
            vec![("a.mkv", 400, File(0)), ("b.mkv", 200, File(0))],
            (0..100).map(|_| ("x.rs", 1, File(2))).collect(),
            vec![],
        ])
    }

    fn map(t: &Toy, area: Area) -> Map<usize, (usize, usize)> {
        lay(t, 0, area, &|| false).unwrap()
    }

    fn named(t: &Toy, m: &Map<usize, (usize, usize)>, name: &str) -> usize {
        m.tiles
            .iter()
            .position(|x| x.item.is_some_and(|i| t.name(i).as_deref() == Some(name)))
            .unwrap()
    }

    fn pixels(e: [u16; 4]) -> f64 {
        f64::from(e[2] - e[0]) * f64::from(e[3] - e[1])
    }

    #[test]
    fn a_box_is_as_large_as_its_share_and_lies_in_its_folder() {
        let t = toy();
        let m = map(&t, AREA);
        for (name, share) in [("films", 0.6), ("notes.txt", 0.3), ("code", 0.1)] {
            let got = pixels(m.tiles[named(&t, &m, name)].edges) / (600.0 * 400.0);
            assert!((got - share).abs() < 0.01, "{name}: {got}");
        }
        for (i, x) in m.tiles.iter().enumerate().skip(1) {
            let up = &m.tiles[x.up as usize];
            assert!((x.up as usize) < i && i < up.end as usize && x.end <= up.end);
            let (a, b) = (x.edges, up.edges);
            assert!(a[0] >= b[0] && a[1] >= b[1] && a[2] <= b[2] && a[3] <= b[3]);
        }
        // An empty folder takes no room.
        assert!(m.tiles.iter().all(|x| x.item != Some((0, 3))));
    }

    #[test]
    fn boxes_of_one_folder_never_overlap() {
        let t = toy();
        let m = map(&t, AREA);
        for (i, a) in m.tiles.iter().enumerate() {
            for (j, b) in m.tiles.iter().enumerate().skip(i + 1) {
                if a.up != b.up || i == 0 || j == 0 {
                    continue;
                }
                let (a, b) = (a.edges, b.edges);
                assert!(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1]);
            }
        }
    }

    #[test]
    fn the_box_under_the_pointer_is_the_innermost_one() {
        let t = toy();
        let m = map(&t, AREA);
        for (i, x) in m.tiles.iter().enumerate() {
            let [l, top, r, b] = x.edges;
            if x.end as usize == i + 1 {
                assert_eq!(m.at((l + r) / 2, (top + b) / 2), Some(i as u32));
            }
        }
        // On a folder's name, the folder.
        let films = named(&t, &m, "films");
        let e = m.tiles[films].edges;
        assert_eq!(m.tiles[films].frame, Frame::Title);
        assert_eq!(m.at(e[0] + 5, e[1] + 5), Some(films as u32));
        assert_eq!(m.at(600, 10), None);
        assert_eq!(m.of_folder(1), Some(films as u32));
        assert_eq!(m.of_item((0, 0)), Some(films as u32));
    }

    #[test]
    fn a_folder_takes_the_kind_that_fills_most_of_it() {
        let t = toy();
        let m = map(&t, AREA);
        assert_eq!(m.tiles[named(&t, &m, "films")].kind, 0);
        assert_eq!(m.tiles[named(&t, &m, "code")].kind, 2);
        assert_eq!(m.tiles[0].kind, 0);
        // One box for the lot, still of the main kind.
        let tiny = map(
            &t,
            Area {
                width: 12,
                height: 8,
                scale: 1.0,
            },
        );
        assert!(tiny.tiles.iter().all(|x| (x.kind as usize) < KINDS));
    }

    #[test]
    fn names_go_to_the_boxes_with_room_for_them() {
        let t = toy();
        let names =
            |m: &Map<_, _>| -> Vec<String> { m.labels.iter().map(|l| l.name.clone()).collect() };
        assert_eq!(
            names(&map(&t, AREA)),
            ["films", "a.mkv", "b.mkv", "notes.txt", "code"]
        );
        // The same window on a sharper screen: the same names.
        let sharp = map(
            &t,
            Area {
                width: 1200,
                height: 800,
                scale: 2.0,
            },
        );
        assert_eq!(names(&sharp), names(&map(&t, AREA)));
        let small = Area {
            width: 60,
            height: 40,
            scale: 1.0,
        };
        assert!(names(&map(&t, small)).is_empty());
    }

    #[test]
    fn a_name_fits_where_it_is_given() {
        let line = f64::from(crate::tokens::line(crate::tokens::CAPTION));
        assert!(f64::from(TITLE) >= line);
        // The title, its folder's lines, and some of what the folder holds.
        assert!(TITLED.1 >= f64::from(TITLE) + 2.0 + LINED);
        assert!(NAMED.1 >= line);
    }

    #[test]
    fn a_small_change_keeps_the_picture_and_a_large_one_does_not() {
        let mut t = toy();
        t.0[0][1].1 = 30_000;
        t.0[0][0].1 = 60_000;
        let m = map(&t, AREA);
        t.0[0][1].1 = 30_200;
        let new = map(&t, AREA);
        assert!(m.looks_like(&new));
        let new = new.placed_as(&m);
        assert_eq!(new.tiles[2].edges, m.tiles[2].edges);
        t.0[0][1].1 = 33_000;
        assert!(!m.looks_like(&map(&t, AREA)));
        t.0[0][1].1 = 30_000;
        t.0[1].push(("c.mkv", 200, What::File(0)));
        assert!(!m.looks_like(&map(&t, AREA)));
    }

    #[test]
    fn it_stops_when_told() {
        let asked = std::cell::Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() > 1
        };
        assert!(lay(&toy(), 0, AREA, &stop).is_none());
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_long_chain_of_folders_ends() {
        let n = 5_000;
        let mut t: Vec<Vec<_>> = (0..n)
            .map(|i| vec![("d", 9, What::Folder(i + 1))])
            .collect();
        t.push(vec![("f", 9, What::File(1))]);
        let m = map(&Toy(t), AREA);
        assert!(m.tiles.len() < 300);
    }

    #[test]
    fn every_pixel_is_painted_and_boxes_have_their_kinds_colour() {
        let grey = |v| Rgba {
            r: v,
            g: v,
            b: v,
            a: 1.0,
        };
        let mut kinds = [grey(0.5); KINDS];
        kinds[3] = Rgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let look = Look {
            kinds,
            line: grey(0.1),
            title: grey(1.0),
        };
        let t = toy();
        let m = map(&t, AREA);
        let px = m.paint(&look);
        assert_eq!(px.len(), 600 * 400 * 4);
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let at = |x: u16, y: u16| &px[(y as usize * 600 + x as usize) * 4..][..3];
        let e = m.tiles[named(&t, &m, "notes.txt")].edges;
        let p = at((e[0] + e[2]) / 2, (e[1] + e[3]) / 2);
        assert!(p[0] > 200 && p[1] == 0, "{p:?}");
        // Lit from the top left.
        assert!(at(e[0] + 2, e[1] + 2)[0] > at(e[2] - 3, e[3] - 3)[0]);
        let f = m.tiles[named(&t, &m, "films")].edges;
        assert_eq!(at(f[0] + 4, f[1] + 4), [255, 255, 255]);
        assert_eq!(at(f[0], f[1]), [25, 25, 25]);
        // Nothing to show is still a picture.
        let none = lay(&t, 3, AREA, &|| false).unwrap();
        assert_eq!(none.paint(&look).len(), px.len());
    }
}
