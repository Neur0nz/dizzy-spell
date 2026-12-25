"""Build the website: the landing page (site/) with the docs (docs/, by mdBook) under docs/.

    python scripts/site.py build            # into target/site, then check every link in it
    python scripts/site.py build --released # as once a release is out: with download links
    python -m http.server -d target/site    # look at it on http://localhost:8000

Needs mdBook on the PATH, or named with --mdbook (`cargo install mdbook --version 0.5.4`, the
version .github/workflows/site.yml uses). That workflow checks the site on pull requests, and
publishes it to GitHub Pages from `main`.

What is where:
- site/index.html, style.css, demo.js: the landing page. `<!-- if released -->`, `<!-- else -->`
  and `<!-- end -->` hold what differs before the first release, and `{{icon:NAME}}` is replaced
  by crates/ui/assets/symbols/NAME.svg.
- docs/SUMMARY.md: the docs' pages, in order. site/book/: mdBook's settings and our theme for it.
- tokens.css is written here from docs/design/tokens.json, so both have the app's colours.
- scripts/diagrams.py: the docs' diagrams and charts. On GitHub they are images; here the drawing
  itself goes into the page.

The build fails on a link or an anchor that leads nowhere, and on a page that loads anything from
another server.
"""

import argparse
import html
import html.parser
import json
import os
import posixpath
import re
import shutil
import subprocess
import sys
import urllib.parse

import diagrams

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, 'target', 'site')
REPO = 'https://github.com/Neur0nz/dizzy-spell'
SITE = 'https://neur0nz.github.io/dizzy-spell/'


def read(*path):
    with open(os.path.join(ROOT, *path), encoding='utf-8') as f:
        return f.read()


def write(path, text):
    with open(os.path.join(OUT, path), 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)


# --- The mdBook preprocessor -------------------------------------------------------------------

LINK = re.compile(r'(\]\()([^)\s]+)(\))')


def repo_link(page, target):
    """Where a link on `page` (a path in docs/) goes on the site: links that leave docs/ go to
    GitHub, and one to a folder's README.md to the index.html mdBook makes of it."""
    if re.match(r'[a-z][a-z0-9+.-]*:|#|/', target):
        return target
    path, _, anchor = target.partition('#')
    anchor = anchor and '#' + anchor
    full = posixpath.normpath(posixpath.join('docs', posixpath.dirname(page), path))
    if not os.path.exists(os.path.join(ROOT, full)):
        sys.exit(f'docs/{page}: {target} leads to no file')
    if full.startswith('docs/'):
        if posixpath.basename(full) == 'README.md':
            return posixpath.join(posixpath.dirname(path), 'index.md') + anchor
        return target
    kind = 'tree' if os.path.isdir(os.path.join(ROOT, full)) else 'blob'
    return f'{REPO}/{kind}/main/{full}{anchor}'


def drawing(page, line):
    """A line that only shows one of scripts/diagrams.py's drawings becomes the drawing itself, so
    that it takes the page's fonts and theme; its style comes from diagrams.css. The words of the
    line go with it, for people who cannot see it. Any other line gives None."""
    m = re.fullmatch(r'!\[([^\]]*)\]\(([^)]*images/how/[^)]+\.svg)\)', line)
    if not m:
        return None
    svg = read('docs', posixpath.normpath(posixpath.join(posixpath.dirname(page), m[2])))
    svg = re.sub(r'<style>.*?</style>\n', '', svg, flags=re.S)
    svg = re.sub(r'(<desc[^>]*>).*?(</desc>)', lambda d: d[1] + html.escape(m[1]) + d[2], svg, flags=re.S)
    return f'<div class="drawing" tabindex="0">\n{svg}</div>'


def rewrite(page, text):
    out, fenced = [], False
    for line in text.split('\n'):
        if line.lstrip().startswith('```'):
            fenced = not fenced
        elif not fenced:
            line = drawing(page, line) or LINK.sub(lambda m: m[1] + repo_link(page, m[2]) + m[3], line)
        out.append(line)
    return '\n'.join(out)


def links():
    """Read a book from stdin, as mdBook's preprocessors do, and write it with its links changed."""
    _context, book = json.load(sys.stdin)

    def walk(items):
        for item in items:
            chapter = item.get('Chapter') if isinstance(item, dict) else None
            if chapter:
                page = chapter.get('source_path') or chapter.get('path')
                if page:
                    chapter['content'] = rewrite(page, chapter['content'])
                walk(chapter['sub_items'])

    walk(book['items'])
    json.dump(book, sys.stdout)


# --- The build ---------------------------------------------------------------------------------

def tokens_css():
    colours = json.loads(read('docs', 'design', 'tokens.json'))['color']['tokens']
    lines = [f'  --{t["name"]}: light-dark({t["value"]["light"]}, {t["value"]["dark"]});' for t in colours]
    return '/* Written by scripts/site.py from docs/design/tokens.json. */\n:root {\n' + '\n'.join(lines) + '\n}\n'


def landing(text, released):
    def choose(m):
        return m[1] if released else m[2]

    def icon(m):
        svg = read('crates', 'ui', 'assets', 'symbols', m[1] + '.svg').strip()
        return re.sub(r'<svg [^>]*?viewBox="([^"]+)"[^>]*>', r'<svg viewBox="\1" aria-hidden="true">', svg, count=1)

    text = re.sub(r'<!-- if released -->(.*?)<!-- else -->(.*?)<!-- end -->', choose, text, flags=re.S)
    text = re.sub(r'\{\{icon:(\w+)\}\}', icon, text)
    return text.replace('{{site}}', SITE).replace('{{repo}}', REPO)


def build(mdbook, released):
    stale = diagrams.stale()
    if stale:
        sys.exit(f'run scripts/diagrams.py: {", ".join(stale)} differ from what it draws')
    shutil.rmtree(OUT, ignore_errors=True)
    shutil.copytree(os.path.join(ROOT, 'site'), OUT, ignore=shutil.ignore_patterns('book', '*.html'))
    for page in ('index.html', '404.html'):
        write(page, landing(read('site', page), released))
    write('tokens.css', tokens_css())
    write('diagrams.css', diagrams.CSS)
    icons = os.path.join(ROOT, 'crates', 'ui', 'assets', 'icon')
    shutil.copy(os.path.join(icons, 'dizzy-spell-small.svg'), os.path.join(OUT, 'icon.svg'))
    shutil.copy(os.path.join(ROOT, 'crates', 'ui', 'fonts', 'LICENSE-OFL.txt'), os.path.join(OUT, 'fonts'))
    subprocess.run([mdbook, 'build', os.path.join(ROOT, 'site', 'book'), '-d', os.path.join(OUT, 'docs')], check=True)


# --- The check ---------------------------------------------------------------------------------

class Page(html.parser.HTMLParser):
    def __init__(self, text):
        super().__init__()
        self.ids, self.links, self.loads = set(), [], []
        self.feed(text)

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if a.get('id'):
            self.ids.add(a['id'])
        if tag == 'a' and a.get('href'):
            self.links.append(a['href'])
        elif tag == 'link' and a.get('href') and a.get('rel') != 'canonical':
            self.loads.append(a['href'])
        elif a.get('src'):
            self.loads.append(a['src'])
        for part in (a.get('srcset') or '').split(','):
            if part.strip():
                self.loads.append(part.split()[0])


def check():
    pages = {}
    for folder, _, files in os.walk(OUT):
        for f in files:
            if f.endswith('.html'):
                path = os.path.relpath(os.path.join(folder, f), OUT).replace(os.sep, '/')
                pages[path] = Page(read(OUT, path))
    wrong = []
    base = urllib.parse.urlparse(SITE).path
    for path, page in pages.items():
        for target in page.links + page.loads:
            url = urllib.parse.urlparse(target)
            if url.scheme or url.netloc:
                if target in page.loads and url.scheme != 'data':
                    wrong.append(f'{path}: loads {target} from another server')
                continue
            if url.path.startswith(base):
                to = url.path[len(base):]
            elif path.endswith('404.html') and url.path and not url.path.startswith('/'):
                # mdBook gives its own 404 page a <base>.
                to = posixpath.normpath(posixpath.join('docs', url.path))
            else:
                to = posixpath.normpath(posixpath.join(posixpath.dirname(path), urllib.parse.unquote(url.path))) \
                    if url.path else path
            if to in ('', '.') or os.path.isdir(os.path.join(OUT, to)):
                to = posixpath.normpath(posixpath.join(to, 'index.html'))
            if not os.path.isfile(os.path.join(OUT, to)):
                wrong.append(f'{path}: {target} leads nowhere')
            elif url.fragment and to in pages and urllib.parse.unquote(url.fragment) not in pages[to].ids:
                wrong.append(f'{path}: {target}: no such heading')
    for w in sorted(set(wrong)):
        print(w, file=sys.stderr)
    print(f'{len(pages)} pages, {len(set(wrong))} broken links')
    return not wrong


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest='do', required=True)
    b = sub.add_parser('build')
    b.add_argument('--released', action='store_true', help='with links to the latest release')
    b.add_argument('--mdbook', default='mdbook')
    pre = sub.add_parser('links', help="mdBook's preprocessor; mdBook runs it")
    pre.add_argument('supports', nargs='*')
    a = p.parse_args()
    if a.do == 'links':
        if not a.supports:  # `links supports html` only asks whether it can: it can.
            links()
        return
    build(a.mdbook, a.released)
    if not check():
        sys.exit(1)


if __name__ == '__main__':
    main()
