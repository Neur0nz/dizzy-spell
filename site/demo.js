// The window at the top of the landing page: a small search over made-up files. It knows a part of
// the app's syntax (docs/guide/search-syntax.md) and says so when it is asked for more.
{
  const KB = 1e3, MB = 1e6, GB = 1e9;
  // name, folder, size, hours since it changed, the text inside (for content:)
  const FILES = [
    ['Reports', 'Documents', 0, 3],
    ['Report 2026 Q4 draft.docx', 'Documents/Reports', 180 * KB, 3, 'The station ran 91 days out of 92, inside its budget.'],
    ['weather-report-export.csv', 'Downloads', 560 * KB, 27],
    ['report.rs', 'Projects/weather-station/src', 9 * KB, 120],
    ['Energy report.pdf', 'Documents/Reports', 840 * KB, 330],
    ['Report cover.png', 'Documents/Reports', 310 * KB, 360],
    ['report-template.docx', 'Downloads', 44 * KB, 580],
    ['Report 2026 Q3.docx', 'Documents/Reports', 220 * KB, 1010],
    ['Insurance report.pdf', 'Documents/Contracts', 230 * KB, 2210],
    ['Annual report 2025.pdf', 'Documents/Reports', 1.9 * MB, 7250, 'Income, costs and the budget for the year.'],
    ['Invoice 1042.pdf', 'Documents/Invoices', 96 * KB, 30],
    ['Invoice 1041.pdf', 'Documents/Invoices', 94 * KB, 700],
    ['invoice-template.xlsx', 'Documents/Invoices', 38 * KB, 2900],
    ['Projects', '', 0, 5],
    ['weather-station', 'Projects', 0, 5],
    ['main.rs', 'Projects/weather-station/src', 14 * KB, 5],
    ['sensors.rs', 'Projects/weather-station/src', 22 * KB, 50],
    ['Cargo.toml', 'Projects/weather-station', 2 * KB, 52],
    ['README.md', 'Projects/weather-station', 3 * KB, 76, 'Eight sensors and a mast. The budget is in Documents.'],
    ['readings.db', 'Projects/weather-station/data', 1.2 * GB, 1],
    ['Second mast.docx', 'Documents/Mast', 61 * KB, 9, 'The council agreed to a budget for the second mast.'],
    ['Fence.md', 'Documents/Notes', 1 * KB, 144, 'Three quotes. The cheapest is inside the budget.'],
    ['Reading list.md', 'Documents/Notes', 2 * KB, 220, 'A book about clouds, a book about wind.'],
    ['Résumé.pdf', 'Documents', 120 * KB, 4100],
    ['Budget 2027.xlsx', 'Documents', 77 * KB, 26, 'Budget by month.'],
    ['Kite on the hill.jpg', 'Pictures/2026', 6.1 * MB, 250],
    ['First snow.jpg', 'Pictures/2026', 5.4 * MB, 96],
    ['Harbour.jpg', 'Pictures/2025', 7.7 * MB, 5200],
    ['Mast, north side.png', 'Pictures/2026', 11.3 * MB, 610],
    ['Garden timelapse.mp4', 'Videos', 2.4 * GB, 1900],
    ['Alps 2025.mp4', 'Videos', 5.8 * GB, 4900],
    ['fedora-workstation.iso', 'Downloads', 2.9 * GB, 410],
    ['station-backup.tar.gz', 'Backups', 1.1 * GB, 170],
    ['Rain on a tent.flac', 'Music', 44 * MB, 3300],
  ];
  const KINDS = {
    folder: ['folder_fill1', 'light-dark(#e0a21b, #e6ab2e)'], doc: ['article_fill1', 'light-dark(#1a66d6, #5b9bff)'],
    pdf: ['picture_as_pdf_fill1', 'light-dark(#c9372c, #ff7b72)'], sheet: ['table_fill1', 'light-dark(#1b7f4b, #4cc38a)'],
    image: ['image_fill1', 'light-dark(#0b8a80, #2dc7bb)'], video: ['video_file_fill1', 'light-dark(#8a3fc0, #c792ea)'],
    audio: ['audio_file_fill1', 'light-dark(#8a3fc0, #c792ea)'], zip: ['folder_zip_fill1', 'light-dark(#8a6414, #d8b25a)'],
    code: ['code_blocks_fill1', 'light-dark(#44505f, #a9b6c4)'], other: ['draft_fill1', 'light-dark(#667080, #9098a5)'],
  };
  const EXT = { docx: 'doc', md: 'doc', pdf: 'pdf', xlsx: 'sheet', csv: 'sheet', jpg: 'image', png: 'image', mp4: 'video',
    flac: 'audio', gz: 'zip', rs: 'code', toml: 'code' };
  const TYPES = { code: ['code'], doc: ['doc', 'pdf', 'sheet'], image: ['image'], folder: ['folder'] };
  // The letters of a Hebrew keyboard, each by the one that shares its key on a US keyboard.
  const HEBREW = Object.fromEntries([...'קראטוןםפשדגכעיחלךזסבהנמצתץ'].map((c, i) => [c, 'ertyuiopasdfghjklzxcvbnm,.'[i]]));

  const $ = id => document.getElementById(id);
  const fold = s => s.normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase();
  const ext = f => (f[2] ? f[0].split('.').pop() : '');
  const kind = f => (f[2] ? EXT[ext(f)] ?? 'other' : 'folder');
  const bytes = s => { const m = /^([\d.]+)([kmg]?)b?$/.exec(s); return m && m[1] * { '': 1, k: KB, m: MB, g: GB }[m[2]]; };
  const literal = s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

  // One word of a search as a test on a file; `marks` gathers what to mark in the names.
  function test(word, marks) {
    if (word.includes('|') && !word.startsWith('regex:')) {
      const any = word.split('|').filter(Boolean).map(w => test(w, marks));
      return f => any.some(t => t(f));
    }
    if (word.length > 1 && word[0] === '!') { const t = test(word.slice(1), []); return f => !t(f); }
    const m = /^([a-z]+):(.*)$/.exec(word);
    if (m) {
      const [, key, value] = m;
      if (!value && !['file', 'folder'].includes(key)) return () => true;
      switch (key) {
        case 'file': return f => f[2] > 0;
        case 'folder': return f => !f[2];
        case 'ext': return f => value.split(/[;,]/).includes(ext(f));
        case 'type': if (TYPES[value]) return f => TYPES[value].includes(kind(f)); break;
        case 'in': return f => ('/' + fold(f[1]) + '/').includes('/' + value.replace(/\/$/, '') + '/');
        case 'content': return f => fold(f[4] ?? '').includes(value);
        case 'size': {
          const over = /^([<>])(.+)$/.exec(value), n = over && bytes(over[2]);
          if (n) return f => f[2] > 0 && (over[1] === '>' ? f[2] > n : f[2] < n);
          break;
        }
        case 'dm': {
          const days = /^(\d+)d$/.exec(value)?.[1] ?? (value === 'today' ? 1 : 0);
          if (+days) return f => f[3] < days * 24;
          break;
        }
        case 'regex': try { const r = new RegExp(value, 'i'); return f => r.test(f[0]); } catch { break; }
      }
      throw word;
    }
    if (/[*?]/.test(word)) {
      const r = new RegExp('^' + literal(word).replace(/\\\*/g, '.*').replace(/\\\?/g, '.') + '$');
      return f => r.test(fold(f[0]));
    }
    marks.push(word);
    return f => fold(f[0]).includes(word);
  }

  function search(text) {
    const words = [...fold(text).matchAll(/(?:[^\s"]|"[^"]*"?)+/g)].map(m => m[0].replace(/"/g, '')).filter(Boolean);
    const marks = [], tests = words.map(w => test(w, marks));
    return { marks, found: FILES.filter(f => tests.every(t => t(f))).sort((a, b) => a[3] - b[3]) };
  }

  // Sums: `20% of 350`, `72 kg to lb`, and plain arithmetic.
  const UNITS = { 'kg lb': 2.204623, 'lb kg': 0.453592, 'km mi': 0.621371, 'mi km': 1.609344, 'cm in': 0.393701, 'in cm': 2.54 };
  function sum(text) {
    let m;
    const s = text.replace(/^=/, '').trim().toLowerCase();
    if ((m = /^([\d.]+)% of ([\d.]+)$/.exec(s))) return m[1] / 100 * m[2];
    if ((m = /^([\d.]+) ?([a-z]+) (?:to|in) ([a-z]+)$/.exec(s))) return UNITS[`${m[2]} ${m[3]}`] * m[1];
    if (!/^[\d.\s()+*/-]+$/.test(s) || !/[+*/]/.test(s)) return NaN;
    let at = 0;
    const t = s.match(/\d*\.?\d+|[()+*/-]/g);
    const one = () => {
      const x = t[at++];
      if (x === '-') return -one();
      if (x === '(') { const v = add(); return t[at++] === ')' ? v : NaN; }
      return parseFloat(x);
    };
    const times = () => { let v = one(); while (t[at] === '*' || t[at] === '/') v = t[at++] === '*' ? v * one() : v / one(); return v; };
    const add = () => { let v = times(); while (t[at] === '+' || t[at] === '-') v = t[at++] === '+' ? v + times() : v - times(); return v; };
    const v = add();
    return at === t.length ? v : NaN;
  }

  const make = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text) e.textContent = text; return e; };

  function marked(name, marks) {
    const e = make('span'), flat = fold(name);
    // An accent folds away without moving a letter only when the lengths agree.
    const spans = flat.length !== name.length ? [] : marks.flatMap(m => {
      const out = [];
      for (let i = flat.indexOf(m); i >= 0; i = flat.indexOf(m, i + m.length)) out.push([i, i + m.length]);
      return out;
    }).sort((a, b) => a[0] - b[0]);
    let at = 0;
    for (const [from, to] of spans) {
      if (from < at) continue;
      e.append(name.slice(at, from), make('mark', '', name.slice(from, to)));
      at = to;
    }
    e.append(name.slice(at));
    return e;
  }

  function size(n) {
    if (!n) return '';
    const [v, u] = n >= GB ? [n / GB, 'GB'] : n >= MB ? [n / MB, 'MB'] : [n / KB, 'KB'];
    return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${u}`;
  }

  const NOW = new Date();
  function when(hours) {
    const d = new Date(NOW - hours * 36e5), day = x => new Date(x.getFullYear(), x.getMonth(), x.getDate());
    const time = d.toTimeString().slice(0, 5), days = Math.round((day(NOW) - day(d)) / 864e5);
    if (days < 2) return `${['Today', 'Yesterday'][days]} ${time}`;
    return d.toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
  }

  function row(f, marks) {
    const li = make('li'), name = make('div', 'name');
    const [icon, colour] = KINDS[kind(f)];
    name.append($('icons').content.getElementById(icon).firstElementChild.cloneNode(true));
    name.style.setProperty('--c', colour);
    name.append(marked(f[0], marks));
    li.append(name, make('span', 'in', f[1] || 'Home'), make('span', 'num', size(f[2])), make('span', 'num', when(f[3])));
    return li;
  }

  function show() {
    const text = $('q').value, rows = $('rows'), answer = sum(text);
    $('clear').hidden = !text;
    for (const b of $('tries').children) b.setAttribute('aria-pressed', b.textContent === text);
    if (Number.isFinite(answer)) {
      const li = make('li', 'on answer', String(+answer.toPrecision(8)));
      li.append(make('small', '', 'Enter to copy'));
      rows.replaceChildren(li);
      $('count').textContent = 'Answer';
      return;
    }
    let got;
    try {
      got = search(text);
      if (!got.found.length && /[א-ת]/.test(text)) got = search(text.replace(/[א-ת]/g, c => HEBREW[c] ?? c));
    } catch (word) {
      if (typeof word !== 'string') throw word;
      rows.replaceChildren(make('li', 'none', `This small copy doesn’t know “${word}”. The app may.`));
      $('count').textContent = '';
      return;
    }
    const n = got.found.length;
    rows.replaceChildren(...(n ? got.found.slice(0, 10).map(f => row(f, got.marks)) : [make('li', 'none', 'No file here has that name.')]));
    if (n) rows.firstChild.classList.add('on');
    $('count').textContent = `${n} ${n === 1 ? 'result' : 'results'}`;
  }

  $('q').addEventListener('input', show);
  $('clear').addEventListener('click', () => { $('q').value = ''; show(); $('q').focus(); });
  $('tries').addEventListener('click', e => {
    if (e.target.tagName !== 'BUTTON') return;
    $('q').value = e.target.textContent;
    show();
  });
  show();
}
