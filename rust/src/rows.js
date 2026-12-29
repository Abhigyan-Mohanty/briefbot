(s) => [...document.querySelectorAll(s.row)].filter(r => r.offsetParent !== null).map(r => {
  const q = k => {  // try each comma-separated selector in priority order
    for (const sel of (s[k] || '').split(',').map(x => x.trim()).filter(Boolean)) {
      const el = r.querySelector(sel); if (el) return el;
    }
    return null;
  };
  const txt = el => (el ? el.textContent.trim() : '');
  const f = q('from'), d = q('date'), t = f && (f.matches('[title]') ? f : f.querySelector('[title]'));
  return {name: f ? (f.getAttribute('name') || txt(f)) : '',
          email: f ? (f.getAttribute('email') || (t ? t.getAttribute('title') : '') || '') : '',
          subject: txt(q('subject')), snippet: txt(q('snippet')).replace(/^-\s*/, ''),
          date: d ? (d.getAttribute('title') || txt(d)) : '',
          id: (q('id') && q('id').getAttribute(s.id_attr)) || ''};
})
