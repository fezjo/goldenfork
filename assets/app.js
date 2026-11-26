(function () {
  'use strict';

  var bootEl = document.getElementById('boot');
  var BOOT = JSON.parse(bootEl.textContent || '{}');
  var SC = BOOT.score || {};
  var LIVE = BOOT.mode === 'live';

  var $ = function (s) { return document.querySelector(s); };

  var COLS = [
    { k: 'full_name',   label: 'Fork',      type: 'fork', on: true },
    { k: 'score',       label: 'Score',     type: 'score', on: true, num: true },
    { k: 'stars',       label: 'Stars',     type: 'num', on: true },
    { k: 'children',    label: 'Forks',     type: 'num', on: true },
    { k: 'ahead',       label: 'Ahead',     type: 'num', on: true },
    { k: 'behind',      label: 'Behind',    type: 'num', on: true },
    { k: 'divergence',  label: 'Diverged',  type: 'pct', on: false },
    { k: 'created_at',  label: 'Forked',    type: 'date', on: true },
    { k: 'pushed_at',   label: 'Last push', type: 'date', on: true },
    { k: 'updated_at',  label: 'Last meta', type: 'date', on: false },
    { k: 'language',    label: 'Lang',      type: 'str', on: true },
    { k: 'license',     label: 'License',   type: 'str', on: false },
    { k: 'open_issues', label: 'Issues',    type: 'num', on: false },
    { k: 'depth',       label: 'Depth',     type: 'num', on: false },
    { k: 'archived',    label: 'Arch',      type: 'bool', on: false }
  ];

  var PRESETS = {
    interesting: { sort: 'score', dir: -1 },
    ahead:       { sort: 'ahead', dir: -1 },
    stars:       { sort: 'stars', dir: -1 },
    recent:      { sort: 'pushed_at', dir: -1 },
    diverged:    { sort: 'divergence', dir: -1 },
    forked:      { sort: 'children', dir: -1 },
    newest:      { sort: 'created_at', dir: -1 }
  };

  var EXPORT_COLS = ['full_name', 'html_url', 'parent', 'depth', 'score', 'stars', 'children',
    'ahead', 'behind', 'divergence', 'created_at', 'pushed_at', 'updated_at', 'language',
    'license', 'open_issues', 'archived', 'note'];

  var state = {
    report: null,
    rows: [],
    sort: 'score',
    dir: -1,
    q: '',
    copies: false,
    archived: true,
    cols: {},
    expanded: {},
    limit: 4000,
    ranked: [],
    divergenceHidden: false
  };
  COLS.forEach(function (c) { state.cols[c.k] = c.on; });

  // ---------------------------------------------------------------- helpers
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }
  function fmtInt(n) {
    if (n == null) return '<span class="null">—</span>';
    return Number(n).toLocaleString();
  }
  function fmtCompact(n) {
    if (n == null) return '—';
    if (n < 1000) return String(n);
    if (n < 1e6) return (n / 1000).toFixed(n < 1e4 ? 1 : 0).replace(/\.0$/, '') + 'k';
    return (n / 1e6).toFixed(1).replace(/\.0$/, '') + 'm';
  }
  function rel(iso) {
    if (!iso) return '';
    var ms = Date.now() - Date.parse(iso);
    if (isNaN(ms)) return '';
    var s = Math.max(0, ms / 1000);
    if (s < 60) return 'just now';
    if (s < 3600) return Math.floor(s / 60) + 'm ago';
    if (s < 86400) return Math.floor(s / 3600) + 'h ago';
    var d = Math.floor(s / 86400);
    if (d < 60) return d + 'd ago';
    if (d < 365) return Math.floor(d / 30.4) + 'mo ago';
    return (d / 365).toFixed(1).replace(/\.0$/, '') + 'y ago';
  }
  function dateCell(iso) {
    if (!iso) return '<span class="null">—</span>';
    var day = new Date(iso).toISOString().slice(0, 10);
    return '<span class="date" title="' + esc(iso) + '">' + esc(rel(iso)) +
      ' <span class="faint small">' + esc(day) + '</span></span>';
  }
  function pct(v) {
    if (v == null) return '<span class="null">—</span>';
    return (v * 100).toFixed(0) + '%';
  }
  function isCopy(r) { return r.ahead === 0 && r.stars === 0 && r.children === 0; }

  function filtered() {
    var q = state.q.trim().toLowerCase();
    return state.rows.filter(function (r) {
      if (!state.copies && isCopy(r)) return false;
      if (!state.archived && r.archived) return false;
      if (!q) return true;
      var hay = (r.full_name + ' ' + (r.description || '') + ' ' + (r.language || '') + ' ' + (r.license || '')).toLowerCase();
      return hay.indexOf(q) !== -1;
    });
  }

  function sorted(rows) {
    var k = state.sort;
    var col = null;
    for (var i = 0; i < COLS.length; i++) if (COLS[i].k === k) col = COLS[i];
    var out = rows.slice().sort(function (a, b) {
      var av = a[k], bv = b[k];
      var an = av == null || av === '' || (typeof av === 'number' && isNaN(av));
      var bn = bv == null || bv === '' || (typeof bv === 'number' && isNaN(bv));
      if (an && bn) return a.full_name.localeCompare(b.full_name);
      if (an) return 1;      // nulls always sink, in both directions
      if (bn) return -1;
      var c;
      if (col && (col.type === 'date')) {
        c = Date.parse(av) - Date.parse(bv);
      } else if (typeof av === 'number' && typeof bv === 'number') {
        c = av - bv;
      } else if (col && col.type === 'bool') {
        c = (av ? 1 : 0) - (bv ? 1 : 0);
      } else {
        c = String(av).localeCompare(String(bv), undefined, { sensitivity: 'base' });
      }
      if (c === 0) c = a.full_name.localeCompare(b.full_name);
      return c * state.dir;
    });
    return out;
  }

  function maxScore(rows) {
    var m = 0;
    for (var i = 0; i < rows.length; i++) if (rows[i].score > m) m = rows[i].score;
    return m || 1;
  }

  // ---------------------------------------------------------------- header
  function renderHeader() {
    var rep = state.report;
    var repoEl = $('#repo');
    var fetched = $('#fetched');
    if (!rep) { repoEl.textContent = ''; fetched.textContent = ''; return; }
    var badges = '';
    if (rep.stars > 0) badges += '<span class="badge">★ <b>' + fmtCompact(rep.stars) + '</b></span>';
    if (rep.forks_total > 0) badges += '<span class="badge">⑂ <b>' + fmtCompact(rep.forks_total) + '</b></span>';
    badges += '<span class="badge">branch <b>' + esc(rep.meta.base_branch) + '</b></span>';
    repoEl.innerHTML =
      '<span class="repo"><a href="' + esc(rep.html_url) + '" target="_blank" rel="noopener">' +
      '<span class="owner">' + esc(rep.owner) + '/</span>' + esc(rep.repo) + '</a>' +
      '<span class="badges">' + badges + '</span></span>';
    var m = rep.meta;
    fetched.innerHTML = 'fetched ' + esc(rel(rep.fetched_at)) +
      (m.from_cache ? ' · cached view' : ' · ' + fmtInt(m.api_calls) + ' API calls') +
      ' · ' + fmtInt(m.enriched) + ' enriched' +
      (m.cache_hits ? ' · ' + fmtInt(m.cache_hits) + ' from cache' : '') +
      (m.from_cache ? '' : ' · ' + (m.duration_ms / 1000).toFixed(1) + 's');
    document.title = 'Forks of ' + rep.owner + '/' + rep.repo + ' — goldenfork';
  }

  function renderSummary() {
    var el = $('#summary');
    if (!state.report) { el.innerHTML = ''; return; }
    var rows = state.rows;
    var enriched = 0, ahead = 0, pushed30 = 0, copies = 0, maxDepth = 0;
    var cutoff = Date.now() - 30 * 86400000;
    rows.forEach(function (r) {
      if (r.ahead != null) enriched++;
      ahead += r.ahead || 0;
      if (r.pushed_at && Date.parse(r.pushed_at) > cutoff) pushed30++;
      if (isCopy(r)) copies++;
      if (r.depth > maxDepth) maxDepth = r.depth;
    });
    var m = state.report.meta;
    var forksSub = 'direct';
    if (m.depth > 1) forksSub = 'incl. depth 2+';
    else if (rows.length < state.report.forks_total) forksSub = 'of ' + fmtCompact(state.report.forks_total) + ' direct';
    var cards = [
      ['Forks', fmtInt(rows.length), forksSub],
      ['Ahead/behind known', fmtInt(enriched) + '/' + fmtInt(rows.length), ''],
      ['Commits ahead', fmtCompact(ahead), 'total'],
      ['Pushed ≤30d', fmtInt(pushed30), ''],
      ['Sync copies', fmtInt(copies), state.copies ? 'shown' : 'hidden'],
      ['Depth', String(maxDepth), 'levels']
    ];
    el.innerHTML = cards.map(function (c) {
      return '<div class="card"><div class="k">' + esc(c[0]) + '</div><div class="v">' +
        c[1] + (c[2] ? ' <small>' + esc(c[2]) + '</small>' : '') + '</div></div>';
    }).join('');
  }

  function renderFoot() {
    var rep = state.report;
    var el = $('#foot');
    if (!rep) { el.innerHTML = ''; return; }
    var w = function (v) { return v == null ? '' : String(v); };
    el.innerHTML =
      'score = ' + w(SC.w_ahead) + '·ln(1+ahead) + ' + w(SC.w_stars) + '·ln(1+stars) + ' +
      w(SC.w_children) + '·ln(1+forks) + ' + w(SC.w_recency) + '·recency(' + w(SC.half_life_days) + 'd)' +
      ' − ' + w(SC.w_behind) + '·ln(1+behind) − ' + w(SC.p_archived) + '·archived − ' +
      w(SC.p_sync_copy) + '·sync-copy<br>' +
      esc(rep.target) + ' · base <code>' + esc(rep.meta.base_branch) + '</code>' +
      ' · ' + fmtInt(rep.meta.listed) + ' forks discovered' +
      ' · ' + fmtInt(rep.meta.enriched) + ' enriched' +
      ' · ' + fmtInt(rep.meta.cache_hits) + ' reused from cache' +
      (rep.meta.failed ? ' · ' + fmtInt(rep.meta.failed) + ' failed (will retry)' : '') +
      (rep.meta.rate_remaining != null ? ' · ' + fmtInt(rep.meta.rate_remaining) + ' API calls left this hour' : '') +
      (rep.meta.from_cache ? ' · rendered from cache, no API calls' : '') +
      '<br>Ahead/behind comes from the GitHub compare API. Rows without a value were outside this run\'s budget.';
  }

  // ---------------------------------------------------------------- columns
  function renderColMenu() {
    var pop = $('#colpop');
    pop.innerHTML = COLS.map(function (c) {
      return '<label><input type="checkbox" data-col="' + c.k + '"' +
        (state.cols[c.k] ? ' checked' : '') + '> ' + esc(c.label) + '</label>';
    }).join('');
    pop.querySelectorAll('input').forEach(function (box) {
      box.addEventListener('change', function () {
        var k = box.getAttribute('data-col');
        if (box.checked) state.cols[k] = true; else delete state.cols[k];
        if (k === 'divergence') state.divergenceHidden = !box.checked;
        saveHash();
        renderAll();
      });
    });
  }

  function visibleCols() {
    return COLS.filter(function (c) { return state.cols[c.k]; });
  }

  function renderHead() {
    var cols = visibleCols();
    var html = '<tr>';
    cols.forEach(function (c) {
      var sortable = c.type !== 'fork';
      var active = state.sort === c.k;
      var numeric = c.type === 'num' || c.type === 'score' || c.type === 'pct';
      html += '<th scope="col" class="' + (sortable ? 'sortable ' : '') + (active ? 'active ' : '') +
        (numeric ? 'num' : '') + '" data-k="' + c.k + '">' +
        esc(c.label) +
        (active ? '<span class="arrow">' + (state.dir < 0 ? '▼' : '▲') + '</span>' : '') +
        '</th>';
    });
    html += '</tr>';
    var thead = $('#tbl thead');
    thead.innerHTML = html;
    thead.querySelectorAll('th.sortable').forEach(function (th) {
      th.addEventListener('click', function () {
        var k = th.getAttribute('data-k');
        if (state.sort === k) state.dir = -state.dir;
        else { state.sort = k; state.dir = -1; }
        $('#preset').value = '';
        saveHash();
        renderAll();
      });
    });
  }

  // ---------------------------------------------------------------- rows
  function breakdown(r) {
    var ahead = r.ahead == null ? 0 : r.ahead;
    var behind = r.behind == null ? 0 : r.behind;
    var days = r.pushed_at ? Math.max(0, (Date.now() - Date.parse(r.pushed_at)) / 86400000) : Infinity;
    var rec = isFinite(days) ? Math.pow(0.5, days / SC.half_life_days) : 0;
    var parts = [
      [r.ahead == null ? 'commits ahead (not measured)' : 'commits ahead (' + ahead + ')', (SC.w_ahead || 0) * Math.log1p(ahead)],
      ['stars (' + r.stars + ')', (SC.w_stars || 0) * Math.log1p(r.stars)],
      ['children (' + r.children + ')', (SC.w_children || 0) * Math.log1p(r.children)],
      ['recency', (SC.w_recency || 0) * rec]
    ];
    if (r.description && r.description.trim()) parts.push(['has description', SC.w_description || 0]);
    if (r.license) parts.push(['has license', SC.w_license || 0]);
    if (behind > 0) parts.push(['behind (' + behind + ')', -(SC.w_behind || 0) * Math.log1p(behind)]);
    if (r.archived) parts.push(['archived', -(SC.p_archived || 0)]);
    if (r.ahead === 0 && r.stars === 0 && r.children === 0) parts.push(['sync copy', -(SC.p_sync_copy || 0)]);
    return parts;
  }

  function rowHtml(r, rank, max, colCount) {
    var cols = visibleCols();
    var name = esc(r.name);
    var chips = '';
    if (r.depth >= 2) chips += '<span class="chip d2">depth ' + r.depth + '</span>';
    if (r.archived) chips += '<span class="chip arch">archived</span>';
    var open = !!state.expanded[r.full_name];
    var tr = '<tr class="row' + (isCopy(r) ? ' dim' : '') + '" data-name="' + esc(r.full_name) + '">';
    cols.forEach(function (c) {
      switch (c.type) {
        case 'fork':
          tr += '<td class="fork"><div class="name"><a href="' + esc(r.html_url) +
            '" target="_blank" rel="noopener"><span class="faint">' + esc(r.owner) + '/</span>' +
            name + '</a>' + chips + '</div>' +
            (r.description ? '<div class="desc">' + esc(r.description) + '</div>' : '') + '</td>';
          break;
        case 'score':
          var w = max > 0 ? Math.max(0, Math.min(100, (r.score / max) * 100)) : 0;
          tr += '<td class="num score-cell"><div class="score-wrap"><span class="score-bar"><i style="width:' +
            w.toFixed(1) + '%"></i></span><span class="score-val">' + r.score.toFixed(1) + '</span></div></td>';
          break;
        case 'num':
          var val = r[c.k];
          if (c.k === 'ahead') {
            tr += '<td class="num"><span class="ahead' + (!val ? ' zero' : '') + '" title="' +
              (r.ahead == null ? 'not enriched — outside the compare budget' : 'commits not in ' + esc(state.report.meta.base_branch)) +
              '">' + (val == null ? '—' : fmtInt(val)) + '</span></td>';
          } else if (c.k === 'behind') {
            tr += '<td class="num"><span class="behind' + (!val ? ' zero' : '') + '">' + (val == null ? '—' : fmtInt(val)) + '</span></td>';
          } else {
            tr += '<td class="num">' + fmtInt(val) + '</td>';
          }
          break;
        case 'pct':
          tr += '<td class="num">' + pct(r.divergence) + '</td>';
          break;
        case 'date':
          tr += '<td>' + dateCell(r[c.k]) + '</td>';
          break;
        case 'str':
          tr += '<td>' + (r[c.k] ? esc(r[c.k]) : '<span class="null">—</span>') + '</td>';
          break;
        case 'bool':
          tr += '<td>' + (r[c.k] ? 'yes' : '<span class="null">—</span>') + '</td>';
          break;
        default:
          tr += '<td></td>';
      }
    });
    tr += '</tr>';

    if (open) {
      var bd = breakdown(r).map(function (p) {
        return '<div class="row"><span>' + esc(p[0]) + '</span><span>' + p[1].toFixed(2) + '</span></div>';
      }).join('');
      var cmp = 'https://github.com/' + state.report.target + '/compare/' +
        encodeURIComponent(state.report.meta.base_branch) + '...' +
        encodeURIComponent(r.owner) + ':' + encodeURIComponent(r.default_branch || state.report.meta.base_branch);
      var parent = r.parent ? ('https://github.com/' + r.parent) : null;
      tr += '<tr class="detail"><td colspan="' + colCount + '"><div class="detail-inner"><div>' +
        '<h4>About this fork</h4><p>' + (r.description ? esc(r.description) : '<span class="faint">No description.</span>') + '</p>' +
        '<div class="links">' +
        '<a class="btn" href="' + esc(r.html_url) + '" target="_blank" rel="noopener">Fork ↗</a>' +
        '<a class="btn" href="' + esc(cmp) + '" target="_blank" rel="noopener">Compare ↗</a>' +
        (parent ? '<a class="btn" href="' + esc(parent) + '" target="_blank" rel="noopener">Parent ↗</a>' : '') +
        '<a class="btn" href="https://github.com/' + esc(r.full_name) + '/network/members" target="_blank" rel="noopener">Network ↗</a>' +
        '</div>' +
        (r.note ? '<div class="error" style="margin-top:10px">' + esc(r.note) + '</div>' : '') +
        '</div><div>' +
        '<h4>Details</h4><dl class="kv">' +
        '<dt>ahead</dt><dd>' + (r.ahead == null ? 'unknown' : fmtInt(r.ahead)) + '</dd>' +
        '<dt>behind</dt><dd>' + (r.behind == null ? 'unknown' : fmtInt(r.behind)) + '</dd>' +
        '<dt>diverged</dt><dd>' + pct(r.divergence) + '</dd>' +
        '<dt>forked</dt><dd>' + (r.created_at ? esc(r.created_at.slice(0, 10)) : '—') + '</dd>' +
        '<dt>last push</dt><dd>' + (r.pushed_at ? esc(r.pushed_at.slice(0, 19).replace('T', ' ')) + 'Z' : '—') + '</dd>' +
        '<dt>branch</dt><dd><code>' + esc(r.default_branch || '?') + '</code></dd>' +
        '<dt>stars / forks</dt><dd>' + fmtInt(r.stars) + ' / ' + fmtInt(r.children) + '</dd>' +
        '<dt>issues+PRs</dt><dd>' + fmtInt(r.open_issues) + '</dd>' +
        '<dt>language</dt><dd>' + esc(r.language || '—') + '</dd>' +
        '<dt>license</dt><dd>' + esc(r.license || '—') + '</dd>' +
        '<dt>depth</dt><dd>' + r.depth + (r.parent ? ' (parent ' + esc(r.parent) + ')' : '') + '</dd>' +
        '</dl>' +
        '<h4 style="margin-top:14px">Score breakdown</h4>' +
        '<div class="breakdown">' + bd +
        '<div class="row total"><span>total</span><span>' + r.score.toFixed(2) + '</span></div></div>' +
        '</div></div></td></tr>';
    }
    return tr;
  }

  function renderBody() {
    var tbody = $('#tbl tbody');
    if (!state.report) { tbody.innerHTML = ''; return; }
    var rows = sorted(filtered());
    var max = maxScore(rows);
    var shown = rows.slice(0, state.limit);
    state.ranked = shown;
    var cols = visibleCols();
    var html = shown.map(function (r, i) { return rowHtml(r, i + 1, max, cols.length); }).join('');
    if (!rows.length) {
      html = '<tr><td colspan="' + Math.max(1, cols.length) + '"><div class="empty">No forks match this filter.</div></td></tr>';
    }
    tbody.innerHTML = html;

    var notice = $('#notice');
    if (rows.length > state.limit) {
      notice.textContent = 'Showing the first ' + state.limit.toLocaleString() + ' of ' +
        rows.length.toLocaleString() + ' matching forks — narrow the filter to see the rest.';
    } else {
      notice.textContent = rows.length.toLocaleString() + ' of ' +
        state.rows.length.toLocaleString() + ' forks' +
        (rows.length !== state.rows.length ? ' (filtered)' : '');
    }
  }

  function renderBanner() {
    var el = $('#banner');
    var warning = state.report && state.report.meta && state.report.meta.warning;
    if (!warning) {
      el.classList.add('hidden');
      el.textContent = '';
      return;
    }
    el.textContent = '⚠ ' + warning;
    el.classList.remove('hidden');
  }

  function renderAll() {
    renderBanner();
    renderHeader();
    renderSummary();
    renderHead();
    renderBody();
    renderFoot();
  }

  // ---------------------------------------------------------------- data
  // Divergence only exists for forks whose ahead/behind we measured. Show the
  // column exactly when there is something in it, unless it was hidden on
  // purpose (column picker or a shared URL with hide=divergence).
  function applyDivergenceColumn() {
    var hasData = state.rows.some(function (r) { return r.divergence != null; });
    var want = hasData && !state.divergenceHidden;
    if (!!state.cols.divergence === want) return;
    if (want) state.cols.divergence = true; else delete state.cols.divergence;
    renderColMenu();
  }

  function setData(report) {
    state.report = report;
    state.rows = report.rows || [];
    state.expanded = {};
    applyDivergenceColumn();
    renderAll();
    saveHash();
  }

  // ---------------------------------------------------------------- hash
  function readHash() {
    var h = location.hash.replace(/^#/, '');
    if (!h) return;
    var p = new URLSearchParams(h);
    if (p.get('sort')) state.sort = p.get('sort');
    if (p.get('dir')) state.dir = p.get('dir') === '1' ? 1 : -1;
    if (p.get('q')) state.q = p.get('q');
    if (p.get('copies') === '1') state.copies = true;
    if (p.get('archived') === '0') state.archived = false;
    if (p.get('hide')) {
      p.get('hide').split(',').forEach(function (k) {
        delete state.cols[k];
        if (k === 'divergence') state.divergenceHidden = true;
      });
    }
    var preset = p.get('preset');
    if (preset && PRESETS[preset]) {
      state.sort = PRESETS[preset].sort;
      state.dir = PRESETS[preset].dir;
    }
  }
  var hashTimer = null;
  function saveHash() {
    clearTimeout(hashTimer);
    hashTimer = setTimeout(function () {
      var p = new URLSearchParams();
      if (state.sort !== 'score') p.set('sort', state.sort);
      if (state.dir !== -1) p.set('dir', String(state.dir));
      if (state.q) p.set('q', state.q);
      if (state.copies) p.set('copies', '1');
      if (!state.archived) p.set('archived', '0');
      var hidden = COLS.filter(function (c) { return !state.cols[c.k]; }).map(function (c) { return c.k; });
      var defaultHidden = COLS.filter(function (c) { return !c.on; }).map(function (c) { return c.k; });
      if (hidden.sort().join(',') !== defaultHidden.sort().join(',')) p.set('hide', hidden.join(','));
      var h = p.toString();
      try { history.replaceState(null, '', h ? '#' + h : location.pathname + location.search); } catch (e) {}
    }, 250);
  }

  // ---------------------------------------------------------------- CSV
  function csvCell(v) {
    if (v == null) return '';
    var s = String(v);
    if (/[",\n]/.test(s)) return '"' + s.replace(/"/g, '""') + '"';
    return s;
  }
  function downloadCsv() {
    var rows = sorted(filtered());
    var lines = [EXPORT_COLS.join(',')];
    rows.forEach(function (r) {
      lines.push(EXPORT_COLS.map(function (k) { return csvCell(r[k]); }).join(','));
    });
    var blob = new Blob([lines.join('\n') + '\n'], { type: 'text/csv;charset=utf-8' });
    var a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = (state.report ? state.report.owner + '__' + state.report.repo : 'goldenfork') + '__forks.csv';
    document.body.appendChild(a); a.click(); document.body.removeChild(a);
    setTimeout(function () { URL.revokeObjectURL(a.href); }, 1000);
  }

  // ---------------------------------------------------------------- live
  function setProgress(p) {
    $('#progress').classList.remove('hidden');
    var pctv = 0;
    var indeterminate = false;
    if (p.phase === 'listing' || p.phase === 'upstream') {
      indeterminate = true;
    } else if (p.planned > 0) {
      pctv = Math.min(100, (p.enriched / p.planned) * 100);
    }
    $('#progress').classList.toggle('indeterminate', indeterminate);
    $('#fill').style.width = pctv + '%';
    var text = p.phase;
    if (p.phase === 'listing') text = 'listing forks · ' + fmtCompact(p.discovered) + ' found';
    else if (p.phase === 'enriching') text = 'enriching ' + p.enriched + '/' + p.planned +
      ' · ' + fmtCompact(p.discovered) + ' forks' + (p.cache_hits ? ' · ' + p.cache_hits + ' cached' : '');
    else if (p.phase === 'done') text = 'done · ' + p.message;
    else if (p.message) text = p.phase + ' · ' + p.message;
    $('#ptext').textContent = text;
  }

  function crawl(q) {
    $('#crawlerr').classList.add('hidden');
    $('#crawlbtn').disabled = true;
    $('#progress').classList.remove('hidden');
    $('#ptext').textContent = 'starting…';
    $('#fill').style.width = '0%';
    fetch('/api/crawl?q=' + encodeURIComponent(q))
      .then(function (r) {
        if (!r.ok) return r.text().then(function (t) { throw new Error(t); });
        return r.json();
      })
      .then(function (job) { poll(job.id); })
      .catch(function (e) { fail(e); });
  }

  function fail(e) {
    $('#crawlbtn').disabled = false;
    $('#crawlerr').textContent = String(e.message || e);
    $('#crawlerr').classList.remove('hidden');
  }

  function poll(id) {
    fetch('/api/status?id=' + encodeURIComponent(id))
      .then(function (r) { return r.json(); })
      .then(function (s) {
        if (s.progress) setProgress(s.progress);
        if (s.state === 'done') {
          fetch('/api/data?id=' + encodeURIComponent(id))
            .then(function (r) { return r.json(); })
            .then(function (d) {
              setData(d);
              $('#crawlbtn').disabled = false;
              $('#crawlq').blur();
            });
        } else if (s.state === 'error') {
          fail(new Error(s.error || 'crawl failed'));
        } else {
          setTimeout(function () { poll(id); }, 600);
        }
      })
      .catch(function (e) { fail(e); });
  }

  // ---------------------------------------------------------------- wiring
  function wire() {
    $('#filter').addEventListener('input', function (e) {
      state.q = e.target.value;
      saveHash();
      renderBody();
    });
    $('#preset').addEventListener('change', function (e) {
      var p = PRESETS[e.target.value];
      if (!p) return;
      state.sort = p.sort;
      state.dir = p.dir;
      // Sorting by a hidden column looks broken; reveal it.
      if (!state.cols[p.sort]) {
        state.cols[p.sort] = true;
        renderColMenu();
      }
      saveHash();
      renderAll();
    });
    $('#copies').addEventListener('change', function (e) {
      state.copies = e.target.checked;
      saveHash();
      renderBody();
    });
    $('#archived').addEventListener('change', function (e) {
      state.archived = e.target.checked;
      saveHash();
      renderBody();
    });
    $('#csv').addEventListener('click', downloadCsv);
    $('#tbl tbody').addEventListener('click', function (e) {
      if (e.target.closest('a')) return;
      var tr = e.target.closest('tr.row');
      if (!tr) return;
      var name = tr.getAttribute('data-name');
      if (state.expanded[name]) delete state.expanded[name];
      else state.expanded[name] = true;
      renderBody();
    });
    document.addEventListener('keydown', function (e) {
      if (e.key === '/' && document.activeElement !== $('#filter') && document.activeElement !== $('#crawlq')) {
        e.preventDefault();
        $('#filter').focus();
      } else if (e.key === 'Escape' && document.activeElement === $('#filter')) {
        $('#filter').value = '';
        state.q = '';
        renderBody();
      }
    });
    if (LIVE) {
      $('#crawlbox').classList.remove('hidden');
      $('#crawlform').addEventListener('submit', function (e) {
        e.preventDefault();
        var q = $('#crawlq').value.trim();
        if (q) crawl(q);
      });
    }
  }

  // ---------------------------------------------------------------- boot
  readHash();
  $('#filter').value = state.q;
  $('#copies').checked = state.copies;
  $('#archived').checked = state.archived;
  renderColMenu();
  wire();

  if (BOOT.data) {
    setData(BOOT.data);
  } else if (LIVE) {
    document.title = 'goldenfork — find the interesting forks';
    $('#notice').textContent = 'Paste a repo to crawl its fork network.';
    $('#summary').innerHTML = '';
    $('#foot').innerHTML = 'Crawls run on your machine through the local goldenfork server, ' +
      'using your GitHub token. Nothing leaves this machine except GitHub API calls.';
    renderHead();
  }
})();
