//! What previews of code leave behind. Colouring compiles each grammar pattern it meets, and
//! each compiled pattern keeps a search cache for every thread that runs it, sized to the
//! pattern: after previews of TypeScript, JavaScript, C# and C++ files on Windows the window held
//! 540 MB more than at start, 300 MB of it in such caches. Now colouring runs on one thread, so
//! there is one cache per pattern, and the grammars are dropped once no preview used them for a
//! while, so a session of previews leaves nothing behind.
//!
//! And what decoding a picture for its preview takes.
//!
//! The counting allocator below is this binary's global allocator, so this file is its own
//! test binary, and its tests take turns, so that nothing else counts while one measures. See
//! `testkit::alloc` and docs/perf/memory.md. Not built with the `mimalloc` feature, whose
//! global allocator in the library would clash with this one.
#![cfg(not(any(miri, feature = "mimalloc")))]

use std::path::{Path, PathBuf};

use dizzy_ui::preview_testing::{colour, is_code, picture, release_grammars};
use testkit::alloc::{exclusive, Counting};

#[global_allocator]
static ALLOC: Counting = Counting::new();

const TS: &str = r###"import { readFile } from "node:fs/promises";
export interface Entry<T extends object = {}> { name: string; size?: number; meta: T }
/** A cache of entries, by name. */
export class Cache<T extends object> implements Iterable<Entry<T>> {
  private readonly items = new Map<string, Entry<T>>();
  constructor(private limit: number = 128) {}
  get(name: string): Entry<T> | undefined { return this.items.get(name); }
  async load(path: string): Promise<void> {
    const text = await readFile(path, { encoding: "utf8" });
    for (const [i, line] of text.split(/\r?\n/g).entries()) {
      if (!line.trim() || line.startsWith("#")) continue;
      const [name, size] = line.split("\t") as [string, string?];
      this.items.set(name, { name, size: size ? Number(size) : undefined, meta: {} as T });
      if (this.items.size > this.limit) throw new RangeError(`line ${i}: over ${this.limit}`);
    }
  }
  *[Symbol.iterator](): Iterator<Entry<T>> { yield* this.items.values(); }
}
type Sizes = { [K in keyof Entry<{}>]?: Entry<{}>[K] extends number ? K : never };
export const total = <T extends object>(c: Cache<T>): number =>
  [...c].reduce((sum, e) => sum + (e.size ?? 0), 0);
enum Mode { Fast = 1 << 0, Safe = 1 << 1, Both = Fast | Safe }
declare module "./cache" { interface Entry<T> { seen?: Date } }
function* pairs<A, B>(a: A[], b: B[]): Generator<[A, B]> { for (const x of a) for (const y of b) yield [x, y]; }
const re = /^(?<key>[a-z_][\w-]*)\s*=\s*(?<value>"[^"]*"|\d+(?:\.\d+)?)$/iu;
abstract class Shape { abstract area(): number; toString() { return `${this.constructor.name}(${this.area().toFixed(2)})`; } }
@sealed class Circle extends Shape { constructor(public r: number) { super(); } area() { return Math.PI * this.r ** 2; } }
let maybe: string | null = null; maybe ??= "x"; const len = maybe?.length!;
namespace Util { export function assert(c: unknown, m?: string): asserts c { if (!c) throw new Error(m); } }
"###;

const JS: &str = r###"'use strict';
const path = require('path');
module.exports = function walk(dir, { depth = Infinity, filter = () => true } = {}) {
  const out = [];
  (function go(d, n) {
    for (const ent of require('fs').readdirSync(d, { withFileTypes: true })) {
      const full = path.join(d, ent.name);
      if (ent.isDirectory() && n < depth) go(full, n + 1);
      else if (filter(full)) out.push({ full, size: ent.size >>> 0, at: new Date() });
    }
  })(dir, 0);
  return out.sort((a, b) => a.full.localeCompare(b.full, undefined, { numeric: true }));
};
class Queue extends Array { async *drain() { while (this.length) yield await this.shift()?.(); } }
const tag = (s, ...v) => s.raw.map((x, i) => x + (v[i] ?? '')).join('');
label: for (let i = 0; i < 10; i++) { if (i % 3 === 0) continue label; else break label; }
export default { walk: module.exports, Queue, tag, re: /[\u0041-\u005A]+/gu, n: 0x1F_FF, big: 10n };
"###;

const CPP: &str = r###"#include <vector>
#include <string_view>
template <typename T, std::size_t N = 16>
class Ring {
public:
    constexpr explicit Ring(T fill = T{}) noexcept { data_.fill(fill); }
    [[nodiscard]] auto size() const -> std::size_t { return (head_ - tail_ + N) % N; }
    template <typename... Args> void emplace(Args&&... args) { data_[head_++ % N] = T(std::forward<Args>(args)...); }
private:
    std::array<T, N> data_{};
    std::size_t head_ = 0, tail_ = 0;
};
namespace dz { inline constexpr std::string_view name = R"(dizzy "spell")"; }
int main(int argc, char** argv) { Ring<int> r; for (int i = 0; i < argc; ++i) r.emplace(i * 0x10); return static_cast<int>(r.size()); }
#define MAX(a, b) ((a) > (b) ? (a) : (b))
"###;

const CS: &str = r###"using System;
using System.Linq;
namespace Dizzy.Spell
{
    public sealed record Entry(string Name, long Size, DateTime Modified);
    public static class Search
    {
        public static IEnumerable<Entry> Largest(this IEnumerable<Entry> all, int n = 10) =>
            all.Where(e => e.Size > 0).OrderByDescending(e => e.Size).Take(n);
        public static async Task<int> CountAsync(string path, CancellationToken ct = default)
        {
            var lines = await File.ReadAllLinesAsync(path, ct).ConfigureAwait(false);
            return lines.Count(l => l is { Length: > 0 } && !l.StartsWith('#'));
        }
        [Obsolete("use Largest")] public static Entry? First(IList<Entry> xs) => xs switch { [] => null, [var x, ..] => x };
    }
    internal interface IShape { double Area { get; } string Name => $"{GetType().Name}: {Area:F2}"; }
}
"###;

const PY: &str = r###"from __future__ import annotations
import dataclasses, re
@dataclasses.dataclass(frozen=True)
class Entry:
    name: str
    size: int = 0
    def human(self) -> str:
        n = float(self.size)
        for unit in ("B", "KB", "MB", "GB"):
            if n < 1024: return f"{n:.1f} {unit}"
            n /= 1024
        return f"{n:.1f} TB"
async def walk(root: str, *, depth: int | None = None) -> list[Entry]:
    pattern = re.compile(r"^(?P<name>[^\t]+)\t(?P<size>\d+)$")
    return [Entry(m["name"], int(m["size"])) async for line in lines(root) if (m := pattern.match(line))]
lambda x: [y ** 2 for y in range(x) if y % 2] or {k: v for k, v in zip("ab", b"ab")}
"###;

const RS: &str = r###"use std::collections::HashMap;
/// A cache of sizes by name.
#[derive(Debug, Default, Clone)]
pub struct Sizes<'a> { by_name: HashMap<&'a str, u64>, total: u64 }
impl<'a> Sizes<'a> {
    pub fn add(&mut self, name: &'a str, size: u64) -> Option<u64> { self.total += size; self.by_name.insert(name, size) }
    pub fn largest(&self) -> impl Iterator<Item = (&&'a str, &u64)> + '_ { self.by_name.iter().filter(|(_, &s)| s > 0x1000) }
}
macro_rules! sizes { ($($n:literal => $s:expr),* $(,)?) => {{ let mut s = Sizes::default(); $(s.add($n, $s);)* s }}; }
fn main() { let s = sizes!("a" => 1, "b" => 2_000); println!("{:?} {}", s.largest().count(), r#"raw "str""#); }
"###;

/// `sample`, repeated `times` with its names numbered, so that the grammar meets many lines.
fn file(dir: &Path, name: &str, sample: &str, times: usize) -> PathBuf {
    let mut text = String::new();
    for i in 0..times {
        text.push_str(&sample.replace("Entry", &format!("Entry{i}")));
    }
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}

#[test]
fn code_previews_keep_one_cache_per_pattern_and_leave_nothing_once_the_grammars_go() {
    let _one_at_a_time = exclusive();
    let dir = testkit::TempDir::new();
    let ts = file(&dir, "cache.ts", TS, 4);
    let others = [
        file(&dir, "walk.js", JS, 4),
        file(&dir, "ring.cpp", CPP, 4),
        file(&dir, "search.cs", CS, 4),
        file(&dir, "entry.py", PY, 4),
        file(&dir, "sizes.rs", RS, 4),
    ];
    let warm = file(&dir, "warm.rs", "fn main() {}\n", 1);

    // Unmeasured: what stays for good (the table of extensions, the themes, the colouring
    // thread, names syntect interns), and the test harness's own first allocations.
    assert!(colour(&warm));
    release_grammars();

    // Telling that a file is code, which the window does for every row selected, reads a table
    // of extensions: the grammars stay unread (1 MB before any pattern is compiled).
    let (all_code, kinds) = ALLOC.measure(|| others.iter().chain([&ts]).all(|f| is_code(f)));
    assert!(all_code);
    assert!(
        kinds.peak < 64 << 10 && kinds.held <= 0,
        "telling the kind read the grammars: {kinds:?}"
    );

    let start = ALLOC.counts().current;
    let held = || ALLOC.counts().current as isize - start as isize;
    let ((one, two), used) = ALLOC.measure(|| {
        assert!(colour(&ts));
        let one = held();
        // The next preview of it, from another worker thread: the same caches serve it.
        std::thread::scope(|s| s.spawn(|| assert!(colour(&ts))).join().unwrap());
        let two = held();
        // The other kinds, from threads side by side, as the preview workers ask.
        std::thread::scope(|s| {
            for f in &others {
                s.spawn(move || assert!(colour(f), "{}", f.display()));
            }
        });
        release_grammars();
        (one, two)
    });

    let mib = |n: isize| n as f64 / (1 << 20) as f64;
    eprintln!(
        "held after one TypeScript file {:.1} MiB, after it again from another thread {:.1} MiB, \
         peak {:.1} MiB, left {} bytes",
        mib(one),
        mib(two),
        mib(used.peak as isize),
        used.held
    );
    assert!(
        one > 4 << 20,
        "the grammars and their caches are in use while colouring: {:.1} MiB",
        mib(one)
    );
    // Before colouring kept to one thread, this second worker added 17 MiB of caches here (and
    // hundreds on Windows, over many workers and real files).
    assert!(
        two - one < 1 << 20,
        "a second thread made caches of its own: {:.1} -> {:.1} MiB",
        mib(one),
        mib(two)
    );
    assert!(
        used.held < 64 << 10,
        "previews left {} bytes behind once the grammars went",
        used.held
    );
}

/// Decoding a photo without transparency holds it once, as it is in the file, and not a second
/// time as RGBA before it is scaled down. A file that only claims to be huge takes nothing: the
/// few bytes here asked for 3 GB, and an allocation that fails ends the program.
#[test]
fn a_photo_is_decoded_once_and_a_claim_is_not_believed() {
    let _one_at_a_time = exclusive();
    let dir = testkit::TempDir::new();
    let png = |name: &str, side: u32, data: &dyn Fn(&mut png::Writer<&mut Vec<u8>>)| {
        let mut file = Vec::new();
        let mut e = png::Encoder::new(&mut file, side, side);
        e.set_color(png::ColorType::Rgb);
        let mut e = e.write_header().unwrap();
        data(&mut e);
        drop(e);
        let p = dir.join(name);
        std::fs::write(&p, file).unwrap();
        p
    };
    const SIDE: usize = 2000;
    let photo = png("photo.png", SIDE as u32, &|e| {
        e.write_image_data(&vec![90; SIDE * SIDE * 3]).unwrap();
    });
    let claims = png("claims.png", 32_768, &|e| {
        e.write_chunk(png::chunk::IDAT, &[0x78, 0x9c, 0, 0])
            .unwrap();
    });
    assert!(picture(&photo, 400));

    let (shown, used) = ALLOC.measure(|| picture(&photo, 400));
    eprintln!("a {SIDE} px photo: {used:?}");
    assert!(shown);
    assert!(used.peak < SIDE * SIDE * 3 + (3 << 20), "{used:?}");

    let (shown, used) = ALLOC.measure(|| picture(&claims, 400));
    eprintln!("a header alone: {used:?}");
    assert!(!shown);
    assert!(used.peak < 1 << 20, "{used:?}");
}
