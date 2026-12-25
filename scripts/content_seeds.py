"""Seed the `content` fuzz target's corpus: real PDFs from pdf.js's test suite and small Office
and text files made here.

Usage, from the repository root:
    python scripts/content_seeds.py [--pdfs N]      # default 200 PDFs

Writes fuzz/corpus/content/ (ignored by git). Each seed is one byte naming the reader (its index
in fuzz_targets/content.rs's KINDS) and then the file. The PDFs come from
raw.githubusercontent.com, listed by pdf.js's test/test_manifest.json; those of them that are
links to other sites are left out. Run it before `scripts/check.py deep` fuzzes, once.
"""

import io
import json
import os
import sys
import urllib.request
import zipfile

KINDS = ['text', 'markup', 'word', 'slides', 'sheet', 'opendocument', 'pdf']
RAW = 'https://raw.githubusercontent.com/mozilla/pdf.js/master/test/'
OUT = os.path.join('fuzz', 'corpus', 'content')
MAX = 1 << 20  # the target's -max_len


def save(kind, name, data):
    if len(data) + 1 > MAX:
        return False
    with open(os.path.join(OUT, f'{kind}-{name}'), 'wb') as f:
        f.write(bytes([KINDS.index(kind)]) + data)
    return True


def zipped(parts):
    b = io.BytesIO()
    with zipfile.ZipFile(b, 'w', zipfile.ZIP_DEFLATED) as z:
        for name, body in parts.items():
            z.writestr(name, body)
    return b.getvalue()


def made():
    w = 'xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"'
    save('word', 'docx', zipped({
        'word/document.xml': f'<w:document {w}><w:body><w:p><w:r><w:t>Quarterly &amp; plan'
                             '</w:t><w:tab/><w:t>שלום</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p>'
                             '<w:r><w:t>a</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body>'
                             '</w:document>',
        'word/header1.xml': f'<w:hdr {w}><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:hdr>'}))
    save('slides', 'pptx', zipped({
        'ppt/slides/slide1.xml': '<p:sld><a:p><a:r><a:t>Title</a:t></a:r></a:p></p:sld>',
        'ppt/slides/slide2.xml': '<p:sld><a:p><a:r><a:t>Body</a:t></a:r><a:br/></a:p></p:sld>',
        'ppt/notesSlides/notesSlide1.xml': '<p:notes><a:p><a:t>note</a:t></a:p></p:notes>'}))
    save('sheet', 'xlsx', zipped({
        'xl/sharedStrings.xml': '<sst><si><t>Name</t></si><si><r><t>Bud</t></r></si></sst>',
        'xl/worksheets/sheet1.xml': '<worksheet><sheetData><row><c t="s"><v>0</v></c><c><v>2024'
                                    '</v></c><c t="inlineStr"><is><t>x</t></is></c></row>'
                                    '</sheetData></worksheet>'}))
    save('opendocument', 'odt', zipped({
        'content.xml': '<office:document-content><office:body><office:text><text:h>T</text:h>'
                       '<text:p>a<text:s/>b<text:tab/>c<text:line-break/>d</text:p>'
                       '</office:text></office:body></office:document-content>',
        'META-INF/manifest.xml': '<manifest/>'}))
    save('markup', 'html', b'<html><head><title>t</title><script>x</script></head><body>'
                           b'<p>a &amp; b &#1488;</p><table><tr><td>1</td><td>2</td></tr></table>'
                           b'<![CDATA[c]]><!-- z --></body></html>')
    save('text', 'utf16', b'\xff\xfe' + 'שלום text'.encode('utf-16-le'))
    save('text', 'cp1255', 'שלום'.encode('cp1255'))


def pdfs(n):
    with urllib.request.urlopen(RAW + 'test_manifest.json', timeout=60) as r:
        manifest = json.load(r)
    names = sorted({os.path.basename(e['file']) for e in manifest
                    if e.get('file', '').startswith('pdfs/') and not e.get('link')})
    got = 0
    for name in names:
        if got >= n:
            break
        try:
            with urllib.request.urlopen(RAW + 'pdfs/' + name, timeout=60) as r:
                data = r.read(MAX)
        except OSError as e:
            print(f'{name}: {e}', file=sys.stderr)
            continue
        got += save('pdf', name, data)
    return got


def main():
    n = int(sys.argv[sys.argv.index('--pdfs') + 1]) if '--pdfs' in sys.argv else 200
    os.makedirs(OUT, exist_ok=True)
    made()
    print(f'{pdfs(n)} PDFs and 7 made files in {OUT}')


if __name__ == '__main__':
    main()
