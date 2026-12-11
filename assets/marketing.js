/*
 * Copyright 2026 Google LLC
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     https://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

(function () {
  'use strict';

  var THEME_KEY = 'adspace-showcase-theme';

  function readSavedTheme() {
    try {
      return window.localStorage.getItem(THEME_KEY);
    } catch (_) {
      return null;
    }
  }

  function writeSavedTheme(theme) {
    try {
      window.localStorage.setItem(THEME_KEY, theme);
    } catch (_) {
      // Ignore storage errors on restricted file:// contexts.
    }
  }

  function applyTheme(theme) {
    if (theme === 'dark') {
      document.documentElement.setAttribute('data-theme', 'dark');
    } else {
      document.documentElement.removeAttribute('data-theme');
    }
    var btn = document.getElementById('theme-toggle');
    if (btn) {
      btn.setAttribute(
        'aria-label',
        theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'
      );
      btn.setAttribute(
        'title',
        theme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'
      );
    }
  }

  function initTheme() {
    var saved = readSavedTheme();
    if (saved === 'dark' || saved === 'light') {
      applyTheme(saved);
    } else if (
      window.matchMedia &&
      window.matchMedia('(prefers-color-scheme: dark)').matches
    ) {
      applyTheme('dark');
    } else {
      applyTheme('light');
    }

    var toggle = document.getElementById('theme-toggle');
    if (toggle) {
      toggle.addEventListener('click', function () {
        var isDark = document.documentElement.getAttribute('data-theme') === 'dark';
        var next = isDark ? 'light' : 'dark';
        applyTheme(next);
        writeSavedTheme(next);
      });
    }
  }

  /* --------------------------------------------------------------------------
   * Scroll Reveal & Navigation Scroll Spy
   * ----------------------------------------------------------------------- */
  function initScrollBehavior() {
    var reveals = document.querySelectorAll('.reveal');
    var reduced =
      window.matchMedia &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;

    if (reduced || !('IntersectionObserver' in window)) {
      reveals.forEach(function (el) {
        el.classList.add('is-visible');
      });
    } else {
      var revealObs = new IntersectionObserver(
        function (entries) {
          entries.forEach(function (entry) {
            if (entry.isIntersecting) {
              entry.target.classList.add('is-visible');
              revealObs.unobserve(entry.target);
            }
          });
        },
        { threshold: 0.08, rootMargin: '0px 0px -32px 0px' }
      );
      reveals.forEach(function (el) {
        revealObs.observe(el);
      });
    }

    var navLinks = Array.prototype.slice.call(
      document.querySelectorAll('.site-nav a[href^="#"]')
    );
    var sections = navLinks
      .map(function (a) {
        var id = a.getAttribute('href').slice(1);
        return document.getElementById(id);
      })
      .filter(Boolean);

    if ('IntersectionObserver' in window && sections.length) {
      var spyObs = new IntersectionObserver(
        function (entries) {
          entries.forEach(function (entry) {
            if (entry.isIntersecting) {
              var id = entry.target.id;
              navLinks.forEach(function (link) {
                var active = link.getAttribute('href') === '#' + id;
                link.classList.toggle('is-active', active);
              });
            }
          });
        },
        { rootMargin: '-35% 0px -55% 0px' }
      );
      sections.forEach(function (sec) {
        spyObs.observe(sec);
      });
    }
  }

  /* --------------------------------------------------------------------------
   * Interactive Studio Showcase (3 Live Workflows)
   * ----------------------------------------------------------------------- */
  var ANOMALY_SERIES = [
    { day: 'Nov 03', val: 4120, lo: 3650, hi: 4620 },
    { day: 'Nov 05', val: 4280, lo: 3690, hi: 4680 },
    { day: 'Nov 07', val: 3980, lo: 3680, hi: 4660 },
    { day: 'Nov 09', val: 4310, lo: 3710, hi: 4700 },
    { day: 'Nov 11', val: 4450, lo: 3740, hi: 4760 },
    { day: 'Nov 13', val: 4190, lo: 3760, hi: 4780 },
    { day: 'Nov 15', val: 4390, lo: 3790, hi: 4810 },
    { day: 'Nov 17', val: 4260, lo: 3800, hi: 4820 },
    {
      day: 'Nov 18',
      val: 5890,
      lo: 3810,
      hi: 4840,
      anomaly: 'high',
      cause:
        'Change History: Q4 Brand Search daily budget raised from $3,800 to $6,200 at 08:14 UTC; Non-Brand PMax bid cap removed.'
    },
    { day: 'Nov 20', val: 4520, lo: 3890, hi: 4990 },
    { day: 'Nov 22', val: 4480, lo: 3910, hi: 5020 },
    {
      day: 'Nov 24',
      val: 2940,
      lo: 3930,
      hi: 5040,
      anomaly: 'low',
      cause:
        'Campaign Breakdown: 3 top EMEA ad groups paused due to merchant feed disapprovals (SKU stock sync lag).'
    },
    { day: 'Nov 26', val: 4410, lo: 3880, hi: 5010 },
    { day: 'Nov 28', val: 4640, lo: 3900, hi: 5030 },
    { day: 'Nov 30', val: 4720, lo: 3920, hi: 5060 }
  ];

  var EXEC_ROWS = [
    {
      campaign: 'US · Brand Search Exact',
      platform: 'Google Ads',
      impressions: 1420000,
      ctr: 8.42,
      roas: 6.8
    },
    {
      campaign: 'Holiday CTV Prospecting',
      platform: 'DV360',
      impressions: 3860000,
      ctr: 0.74,
      roas: 3.1
    },
    {
      campaign: 'Shopping · Top Margin SKUs',
      platform: 'Google Ads',
      impressions: 2150000,
      ctr: 2.38,
      roas: 5.4
    },
    {
      campaign: 'EMEA · Retargeting Dynamic',
      platform: 'DV360',
      impressions: 940000,
      ctr: 1.65,
      roas: 4.7
    },
    {
      campaign: 'YouTube · Product Launch 15s',
      platform: 'Google Ads',
      impressions: 2680000,
      ctr: 1.12,
      roas: 2.9
    }
  ];

  var studioState = {
    tab: 'anomaly',
    selectedAnomaly: 'Nov 18',
    confirmStatus: 'pending', // 'pending' | 'approved' | 'denied'
    sortKey: 'impressions',
    sortDir: 'desc',
    canvasCleared: false,
    canvasTabIdx: 0
  };

  var AGENT_AVATAR_SVG =
    '<svg viewBox="0 0 36 36" fill="none" aria-hidden="true">' +
    '<path d="M18 17L32 24.5L18 32L4 24.5L18 17Z" fill="#00BC2C"/>' +
    '<path d="M18 10L32 17.5L18 25L4 17.5L18 10Z" fill="#0070D4" fill-opacity="0.88"/>' +
    '<path d="M18 3L32 10.5L18 18L4 10.5L18 3Z" fill="#BCD8EC" fill-opacity="0.86"/>' +
    '</svg>';

  var DEMO_JSON_SPECS = {
    anomaly: JSON.stringify(
      {
        surfaceId: 'clicks-anomaly-30d',
        title: 'Daily Clicks vs. 28-Day Expected Range',
        component: 'adk-ui.band_chart',
        windowDays: 28,
        sigma: 2.0,
        timezone: 'UTC',
        outliers: ['Nov 18 (+21.7%)', 'Nov 24 (-25.2%)']
      },
      null,
      2
    ),
    trafficking: JSON.stringify(
      {
        surfaceId: 'cm360-sheet-diff-v3',
        title: 'CM360 Sheet Diff Preview',
        component: 'adk-ui.table',
        profileId: 904218,
        artifact: 'cm360_payloads.json',
        operations: { inserts: 4, patches: 2 }
      },
      null,
      2
    ),
    executive: JSON.stringify(
      {
        surfaceId: 'q4-cross-stack-briefing',
        title: 'Q4 Cross-Stack Executive Briefing',
        component: 'adk-ui.screen',
        kpis: ['Total Impressions: 11.05M', 'Blended CTR: 2.21%', 'Attributed ROAS: 4.6x'],
        rows: 5
      },
      null,
      2
    )
  };

  function escapeHtml(str) {
    return String(str)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;');
  }

  function renderToolCallDetails(label, payload) {
    return (
      '<details class="studio-tool-call">' +
      '  <summary>' +
      escapeHtml(label) +
      '</summary>' +
      '  <pre>' +
      escapeHtml(JSON.stringify(payload, null, 2)) +
      '</pre>' +
      '</details>'
    );
  }

  function renderStudioUserRow(htmlText) {
    return (
      '<div class="studio-msg-row studio-msg-row--user">' +
      '  <span class="studio-avatar" title="User">U</span>' +
      '  <div class="studio-msg-col">' +
      '    <div class="studio-bubble studio-bubble--user">' +
      htmlText +
      '</div>' +
      '  </div>' +
      '</div>'
    );
  }

  function renderStudioAgentRow(options) {
    var bubbleHtml = options.bubbleHtml
      ? '<div class="studio-bubble">' + options.bubbleHtml + '</div>'
      : '';
    var toolsHtml =
      options.tools && options.tools.length
        ? '<div class="studio-tool-calls">' + options.tools.join('') + '</div>'
        : '';
    var extraHtml = options.extraHtml || '';
    var usageHtml = options.usage
      ? '<div class="studio-msg-usage"><span>' +
        escapeHtml(options.usage.tokens) +
        '</span><span class="studio-msg-usage-cost">' +
        escapeHtml(options.usage.cost) +
        '</span></div>'
      : '';

    return (
      '<div class="studio-msg-row">' +
      '  <span class="studio-avatar studio-avatar--agent" title="AdSpace Agent">' +
      AGENT_AVATAR_SVG +
      '</span>' +
      '  <div class="studio-msg-col">' +
      bubbleHtml +
      toolsHtml +
      extraHtml +
      usageHtml +
      '  </div>' +
      '</div>'
    );
  }

  function renderStudioEmptyCanvas() {
    return (
      '<div class="studio-canvas-empty">' +
      '  <h3>Interactive UI Canvas</h3>' +
      '  <p>Charts, sortable tables, KPI dashboards, and interactive forms generated during your conversation appear here.</p>' +
      '  <div class="studio-starter-row">' +
      '    <button type="button" class="studio-starter-btn" data-restore-tab="anomaly">Anomaly Detection</button>' +
      '    <button type="button" class="studio-starter-btn" data-restore-tab="trafficking">CM360 Sheet Trafficking</button>' +
      '    <button type="button" class="studio-starter-btn" data-restore-tab="executive">Executive Dashboard</button>' +
      '  </div>' +
      '</div>'
    );
  }

  function buildBandChartSvg(selectedDay) {
    var w = 540;
    var h = 216;
    var padL = 44;
    var padR = 26;
    var padT = 18;
    var padB = 30;
    var plotW = w - padL - padR;
    var plotH = h - padT - padB;
    var minY = 2400;
    var maxY = 6300;

    function xPos(idx) {
      return padL + (idx / (ANOMALY_SERIES.length - 1)) * plotW;
    }

    function yPos(v) {
      return padT + ((maxY - v) / (maxY - minY)) * plotH;
    }

    var bandUpper = ANOMALY_SERIES.map(function (d, i) {
      return xPos(i).toFixed(1) + ',' + yPos(d.hi).toFixed(1);
    });
    var bandLower = ANOMALY_SERIES.slice()
      .reverse()
      .map(function (d, revIdx) {
        var i = ANOMALY_SERIES.length - 1 - revIdx;
        return xPos(i).toFixed(1) + ',' + yPos(d.lo).toFixed(1);
      });
    var bandPoints = bandUpper.concat(bandLower).join(' ');

    var linePoints = ANOMALY_SERIES.map(function (d, i) {
      return xPos(i).toFixed(1) + ',' + yPos(d.val).toFixed(1);
    }).join(' ');

    var yTicks = [3000, 4000, 5000, 6000]
      .map(function (tick) {
        var y = yPos(tick).toFixed(1);
        return (
          '<line x1="' +
          padL +
          '" y1="' +
          y +
          '" x2="' +
          (w - padR) +
          '" y2="' +
          y +
          '" stroke="var(--hairline)" stroke-dasharray="3 3" />' +
          '<text x="' +
          (padL - 8) +
          '" y="' +
          (parseFloat(y) + 3.5) +
          '" text-anchor="end" font-family="var(--mono)" font-size="10" fill="var(--ink-muted)">' +
          (tick / 1000).toFixed(0) +
          'k</text>'
        );
      })
      .join('');

    var xLabels = ANOMALY_SERIES.map(function (d, i) {
      if (i !== 0 && i !== 4 && i !== 8 && i !== 11 && i !== ANOMALY_SERIES.length - 1) {
        return '';
      }
      return (
        '<text x="' +
        xPos(i).toFixed(1) +
        '" y="' +
        (h - 8) +
        '" text-anchor="middle" font-family="var(--mono)" font-size="9.5" fill="var(--ink-muted)">' +
        d.day +
        '</text>'
      );
    }).join('');

    var markers = ANOMALY_SERIES.map(function (d, i) {
      if (!d.anomaly) return '';
      var cx = xPos(i).toFixed(1);
      var cy = yPos(d.val).toFixed(1);
      var isSelected = d.day === selectedDay;
      var color = d.anomaly === 'high' ? 'var(--accent-amber-fill)' : 'var(--accent-red)';
      return (
        '<g data-anomaly-day="' +
        d.day +
        '" style="cursor:pointer">' +
        '<circle cx="' +
        cx +
        '" cy="' +
        cy +
        '" r="' +
        (isSelected ? 9 : 6.5) +
        '" fill="' +
        color +
        '" fill-opacity="0.26" />' +
        '<circle cx="' +
        cx +
        '" cy="' +
        cy +
        '" r="4.5" fill="' +
        color +
        '" stroke="var(--bg-elevated-solid)" stroke-width="1.6" />' +
        '</g>'
      );
    }).join('');

    return (
      '<svg viewBox="0 0 ' +
      w +
      ' ' +
      h +
      '" role="img" aria-label="Daily clicks plotted against 28-day expected range">' +
      yTicks +
      '<polygon points="' +
      bandPoints +
      '" fill="var(--accent-blue)" fill-opacity="0.14" />' +
      '<polyline fill="none" stroke="var(--accent-blue)" stroke-width="2.2" stroke-linejoin="round" stroke-linecap="round" points="' +
      linePoints +
      '" />' +
      xLabels +
      markers +
      '</svg>'
    );
  }

  function setStudioTab(tab) {
    studioState.tab = tab;
    studioState.canvasCleared = false;
    studioState.canvasTabIdx = 0;
    document.querySelectorAll('[data-demo-tab]').forEach(function (t) {
      t.setAttribute(
        'aria-selected',
        t.getAttribute('data-demo-tab') === tab ? 'true' : 'false'
      );
    });
    renderStudioDemo();
  }

  function renderStudioDemo() {
    var chatEl = document.getElementById('studio-demo-chat');
    var canvasEl = document.getElementById('studio-demo-canvas');
    var statusEl = document.getElementById('studio-demo-status');
    var statusTextEl = document.getElementById('studio-demo-status-text');
    var tokensEl = document.getElementById('studio-demo-tokens');
    var costEl = document.getElementById('studio-demo-cost');
    var sessionSelect = document.getElementById('studio-demo-session');
    var canvasTabsEl = document.getElementById('studio-demo-canvas-tabs');
    if (!chatEl || !canvasEl) return;

    if (sessionSelect && sessionSelect.value !== studioState.tab) {
      sessionSelect.value = studioState.tab;
    }

    var surfaceTabsByWorkflow = {
      anomaly: ['Daily Clicks · Band Chart', 'Outlier Change History'],
      trafficking: ['CM360 Diff Preview (6 ops)', 'cm360_payloads.json'],
      executive: ['Q4 Executive Briefing', 'BigQuery Attribution SQL']
    };

    if (canvasTabsEl) {
      var tabLabels = surfaceTabsByWorkflow[studioState.tab] || [];
      if (studioState.canvasCleared) {
        canvasTabsEl.innerHTML = '';
        canvasTabsEl.style.display = 'none';
      } else {
        canvasTabsEl.style.display = '';
        canvasTabsEl.innerHTML = tabLabels
          .map(function (lbl, idx) {
            var active = studioState.canvasTabIdx === idx;
            return (
              '<button type="button" class="studio-canvas-tab' +
              (active ? ' is-active' : '') +
              '" role="tab" aria-selected="' +
              active +
              '" data-canvas-tab-idx="' +
              idx +
              '">' +
              escapeHtml(lbl) +
              '</button>'
            );
          })
          .join('');
        canvasTabsEl.querySelectorAll('[data-canvas-tab-idx]').forEach(function (btn) {
          btn.addEventListener('click', function () {
            studioState.canvasTabIdx = parseInt(
              btn.getAttribute('data-canvas-tab-idx'),
              10
            );
            renderStudioDemo();
          });
        });
      }
    }

    if (studioState.tab === 'anomaly') {
      if (statusEl) statusEl.className = 'studio-status studio-status--ready';
      if (statusTextEl) statusTextEl.textContent = 'ready';
      if (tokensEl) tokensEl.textContent = '14,290 tok';
      if (costEl) costEl.textContent = '$0.0468';

      var activePoint =
        ANOMALY_SERIES.find(function (d) {
          return d.day === studioState.selectedAnomaly;
        }) || ANOMALY_SERIES[8];

      chatEl.innerHTML =
        renderStudioUserRow(
          'Check daily clicks over the last 30 days on customer <code>418-920-1104</code> against a 28-day ±2σ baseline and explain any outliers.'
        ) +
        renderStudioAgentRow({
          bubbleHtml:
            'Computed deterministic 28-day expected ranges (excluding the unfinished current day and zero-filling missing dates). Found <strong>2 out-of-band days</strong>: a +21.7% spike on <strong>Nov 18</strong> and a -25.2% drop on <strong>Nov 24</strong>. Click either pin on the canvas to inspect its change-history cause.',
          tools: [
            renderToolCallDetails('Tool · googleads_customers_google_ads_search', {
              customer_id: '418-920-1104',
              metrics: ['clicks', 'impressions'],
              window_days: 58,
              timezone: 'UTC'
            }),
            renderToolCallDetails('Tool · render_band_chart', {
              metric: 'clicks',
              window: 28,
              sigma: 2.0,
              outliers_detected: 2
            })
          ],
          usage: {
            tokens: '4,812 in · 628 out',
            cost: '$0.0238'
          }
        });

      if (studioState.canvasCleared) {
        canvasEl.innerHTML = renderStudioEmptyCanvas();
      } else if (studioState.canvasTabIdx === 1) {
        canvasEl.innerHTML =
          '<div class="canvas-card">' +
          '  <div class="canvas-card__header">' +
          '    <h3 class="canvas-card__title">Account Change History · Annotated Outliers</h3>' +
          '    <span class="canvas-card__sub">googleads_customers_google_ads_search · 418-920-1104</span>' +
          '  </div>' +
          '  <div class="data-table-wrap">' +
          '    <table class="data-table">' +
          '      <thead><tr><th>Date</th><th>Observed</th><th>Expected (±2σ)</th><th>Correlated Change Event</th></tr></thead>' +
          '      <tbody>' +
          '        <tr><td><strong>Nov 18</strong></td><td class="is-num">5,890</td><td class="is-num">3,780–4,840</td><td>Q4 Brand Search daily budget raised from $3,800 to $6,200 at 08:14 UTC; Non-Brand PMax bid cap removed.</td></tr>' +
          '        <tr><td><strong>Nov 24</strong></td><td class="is-num">2,940</td><td class="is-num">3,860–4,980</td><td>3 top EMEA ad groups paused due to merchant feed disapprovals (SKU stock sync lag)</td></tr>' +
          '      </tbody>' +
          '    </table>' +
          '  </div>' +
          '</div>';
      } else {
        canvasEl.innerHTML =
          '<div class="canvas-card">' +
          '  <div class="canvas-card__header">' +
          '    <h3 class="canvas-card__title">Daily Clicks vs. 28-Day Expected Range (±2σ)</h3>' +
          '    <span class="canvas-card__sub">28-Day Baseline · TZ: UTC</span>' +
          '  </div>' +
          buildBandChartSvg(activePoint.day) +
          '  <div class="anomaly-pins" role="group" aria-label="Select detected anomaly">' +
          '    <button type="button" class="anomaly-pin-btn" data-select-anomaly="Nov 18" aria-pressed="' +
          (activePoint.day === 'Nov 18') +
          '">Nov 18 · 5,890 clicks (+21.7%)</button>' +
          '    <button type="button" class="anomaly-pin-btn" data-select-anomaly="Nov 24" aria-pressed="' +
          (activePoint.day === 'Nov 24') +
          '">Nov 24 · 2,940 clicks (-25.2%)</button>' +
          '  </div>' +
          '</div>' +
          '<div class="anomaly-inspector">' +
          '  <div>' +
          '    <strong>' +
          activePoint.day +
          ' Outlier Note</strong> · Actual <code>' +
          activePoint.val.toLocaleString() +
          '</code> vs expected <code>' +
          activePoint.lo.toLocaleString() +
          '–' +
          activePoint.hi.toLocaleString() +
          '</code><br />' +
          activePoint.cause +
          '  </div>' +
          '</div>';

        canvasEl
          .querySelectorAll('[data-select-anomaly], [data-anomaly-day]')
          .forEach(function (el) {
            el.addEventListener('click', function () {
              var day =
                el.getAttribute('data-select-anomaly') ||
                el.getAttribute('data-anomaly-day');
              if (day) {
                studioState.selectedAnomaly = day;
                renderStudioDemo();
              }
            });
          });
      }
    } else if (studioState.tab === 'trafficking') {
      if (studioState.confirmStatus === 'pending') {
        if (statusEl) statusEl.className = 'studio-status studio-status--warn';
        if (statusTextEl) statusTextEl.textContent = 'awaiting approval';
      } else if (studioState.confirmStatus === 'approved') {
        if (statusEl) statusEl.className = 'studio-status studio-status--ready';
        if (statusTextEl) statusTextEl.textContent = 'ready';
      } else {
        if (statusEl) statusEl.className = 'studio-status studio-status--ready';
        if (statusTextEl) statusTextEl.textContent = 'ready';
      }
      if (tokensEl) tokensEl.textContent = '19,640 tok';
      if (costEl) costEl.textContent = '$0.0612';

      var confirmStateClass =
        studioState.confirmStatus === 'approved'
          ? 'studio-confirm-card--approved'
          : studioState.confirmStatus === 'denied'
            ? 'studio-confirm-card--rejected'
            : 'studio-confirm-card--pending';
      var confirmBadgeText =
        studioState.confirmStatus === 'approved'
          ? 'Approved'
          : studioState.confirmStatus === 'denied'
            ? 'Denied'
            : 'Confirmation required';

      var confirmActionsOrNote = '';
      if (studioState.confirmStatus === 'pending') {
        confirmActionsOrNote =
          '<div class="studio-confirm-actions">' +
          '  <button type="button" id="demo-approve-btn" class="studio-confirm-btn studio-confirm-btn--primary">Approve &amp; Run</button>' +
          '  <button type="button" id="demo-deny-btn" class="studio-confirm-btn studio-confirm-btn--protected">Deny</button>' +
          '</div>';
      } else if (studioState.confirmStatus === 'approved') {
        confirmActionsOrNote =
          '<p class="studio-confirm-note">Approved — executed 6 CM360 v5 operations. Artifact <code>cm360_payloads.json</code> marked consumed.</p>' +
          '<div class="studio-confirm-actions">' +
          '  <button type="button" id="demo-reset-btn" class="studio-confirm-btn studio-confirm-btn--protected">Reset Gate</button>' +
          '</div>';
      } else {
        confirmActionsOrNote =
          '<p class="studio-confirm-note">Denied by user — cancelled before calling <code>dfareporting</code> v5. Live state unchanged.</p>' +
          '<div class="studio-confirm-actions">' +
          '  <button type="button" id="demo-reset-btn" class="studio-confirm-btn studio-confirm-btn--protected">Reset Gate</button>' +
          '</div>';
      }

      var confirmHtml =
        '<section class="studio-confirm-card ' +
        confirmStateClass +
        '" aria-label="Confirmation for traffic_campaigns_in_cm360_tool">' +
        '  <div class="studio-confirm-header">' +
        '    <div class="studio-confirm-tool-wrap">' +
        '      <span class="studio-confirm-dot" aria-hidden="true"></span>' +
        '      <code class="studio-confirm-tool">traffic_campaigns_in_cm360_tool</code>' +
        '    </div>' +
        '    <span class="studio-confirm-badge">' +
        confirmBadgeText +
        '</span>' +
        '  </div>' +
        '  <details class="studio-confirm-args"' +
        (studioState.confirmStatus === 'pending' ? ' open' : '') +
        '>' +
        '    <summary>Arguments</summary>' +
        '    <pre>' +
        escapeHtml(
          JSON.stringify(
            {
              profile_id: 904218,
              artifact: 'cm360_payloads.json (v3)',
              operations: { inserts: 4, patches: 2 }
            },
            null,
            2
          )
        ) +
        '</pre>' +
        '  </details>' +
        confirmActionsOrNote +
        '</section>';

      chatEl.innerHTML =
        renderStudioUserRow(
          'Validate <code>q4_holiday_trafficking.csv</code>, diff against CM360 profile 904218, and traffic the updates.'
        ) +
        renderStudioAgentRow({
          bubbleHtml:
            studioState.confirmStatus === 'approved'
              ? 'Confirmed and applied all 6 operations to CM360 profile <code>904218</code>. The staged artifact has been marked consumed (one-shot guard).'
              : studioState.confirmStatus === 'denied'
                ? 'Trafficking write cancelled by session owner. CM360 profile <code>904218</code> was not modified.'
                : 'Validated sheet schema and staged 6 operations (4 inserts, 2 patches) against CM360 profile <code>904218</code>. Review the diff table on the canvas and approve below to execute.',
          tools: [
            renderToolCallDetails('Result · parse_sheet_tool', {
              rows_valid: 6,
              artifact_saved: 'cm360_payloads.json'
            })
          ],
          extraHtml: confirmHtml,
          usage: {
            tokens: '6,120 in · 490 out',
            cost: '$0.0294'
          }
        });

      if (studioState.canvasCleared) {
        canvasEl.innerHTML = renderStudioEmptyCanvas();
      } else if (studioState.canvasTabIdx === 1) {
        canvasEl.innerHTML =
          '<div class="canvas-card">' +
          '  <div class="canvas-card__header">' +
          '    <h3 class="canvas-card__title">Artifact · cm360_payloads.json (v3)</h3>' +
          '    <span class="canvas-card__sub">one-shot artifact · consumed=' +
          (studioState.confirmStatus === 'approved' ? 'true' : 'false') +
          '</span>' +
          '  </div>' +
          '  <pre class="canvas-code-pre">' +
          escapeHtml(
            JSON.stringify(
              {
                profileId: 904218,
                digest: 'sha256:9f2c...b41e',
                consumed: studioState.confirmStatus === 'approved',
                inserts: ['US_CTV_Holiday_15s', 'US_Display_300x250', 'Holiday_Hero_HTML5_v2', 'Floodlight_Checkout_Conv'],
                patches: ['Q4_Launch_Rotation_01', 'Q4_Launch_Rotation_02']
              },
              null,
              2
            )
          ) +
          '</pre>' +
          '</div>';
      } else {
        var rowStatus = studioState.confirmStatus === 'approved' ? 'Applied' : 'Staged';
        canvasEl.innerHTML =
          '<div class="canvas-card">' +
          '  <div class="canvas-card__header">' +
          '    <h3 class="canvas-card__title">CM360 Sheet Diff Preview (6 Operations)</h3>' +
          '    <span class="canvas-card__sub">dfareporting v5 · User OAuth</span>' +
          '  </div>' +
          '  <div class="data-table-wrap">' +
          '    <table class="data-table">' +
          '      <thead><tr><th>Action</th><th>Entity</th><th>Name</th><th>Status</th></tr></thead>' +
          '      <tbody>' +
          '        <tr><td><span class="tag tag--green">INSERT</span></td><td>Placement</td><td>US_CTV_Holiday_15s</td><td>' + rowStatus + '</td></tr>' +
          '        <tr><td><span class="tag tag--green">INSERT</span></td><td>Placement</td><td>US_Display_300x250</td><td>' + rowStatus + '</td></tr>' +
          '        <tr><td><span class="tag tag--green">INSERT</span></td><td>Creative</td><td>Holiday_Hero_HTML5_v2</td><td>' + rowStatus + '</td></tr>' +
          '        <tr><td><span class="tag tag--green">INSERT</span></td><td>Event Tag</td><td>Floodlight_Checkout_Conv</td><td>' + rowStatus + '</td></tr>' +
          '        <tr><td><span class="tag tag--blue">PATCH</span></td><td>Ad</td><td>Q4_Launch_Rotation_01</td><td>' + rowStatus + '</td></tr>' +
          '        <tr><td><span class="tag tag--blue">PATCH</span></td><td>Ad</td><td>Q4_Launch_Rotation_02</td><td>' + rowStatus + '</td></tr>' +
          '      </tbody>' +
          '    </table>' +
          '  </div>' +
          '</div>';
      }

      var approveBtn = document.getElementById('demo-approve-btn');
      var denyBtn = document.getElementById('demo-deny-btn');
      var resetBtn = document.getElementById('demo-reset-btn');
      if (approveBtn) {
        approveBtn.addEventListener('click', function () {
          studioState.confirmStatus = 'approved';
          renderStudioDemo();
        });
      }
      if (denyBtn) {
        denyBtn.addEventListener('click', function () {
          studioState.confirmStatus = 'denied';
          renderStudioDemo();
        });
      }
      if (resetBtn) {
        resetBtn.addEventListener('click', function () {
          studioState.confirmStatus = 'pending';
          renderStudioDemo();
        });
      }
    } else {
      if (statusEl) statusEl.className = 'studio-status studio-status--ready';
      if (statusTextEl) statusTextEl.textContent = 'ready';
      if (tokensEl) tokensEl.textContent = '24,810 tok';
      if (costEl) costEl.textContent = '$0.0842';

      var sorted = EXEC_ROWS.slice().sort(function (a, b) {
        var va = a[studioState.sortKey];
        var vb = b[studioState.sortKey];
        var cmp =
          typeof va === 'number'
            ? va - vb
            : String(va).localeCompare(String(vb));
        return studioState.sortDir === 'asc' ? cmp : -cmp;
      });

      var rowsHtml = sorted
        .map(function (r) {
          return (
            '<tr>' +
            '<td>' +
            r.campaign +
            '</td>' +
            '<td><span class="tag">' +
            r.platform +
            '</span></td>' +
            '<td class="is-num">' +
            (r.impressions / 1000000).toFixed(2) +
            'M</td>' +
            '<td class="is-num">' +
            r.ctr.toFixed(2) +
            '%</td>' +
            '<td class="is-num">' +
            r.roas.toFixed(1) +
            'x</td>' +
            '</tr>'
          );
        })
        .join('');

      function sortBtn(key, label, isNum) {
        var dir =
          studioState.sortKey === key
            ? studioState.sortDir === 'asc'
              ? 'ascending'
              : 'descending'
            : 'none';
        var arrow =
          studioState.sortKey === key
            ? studioState.sortDir === 'asc'
              ? ' ↑'
              : ' ↓'
            : '';
        return (
          '<th class="' +
          (isNum ? 'is-num' : '') +
          '"><button type="button" class="sort-btn" data-sort-key="' +
          key +
          '" aria-sort="' +
          dir +
          '">' +
          label +
          arrow +
          '</button></th>'
        );
      }

      chatEl.innerHTML =
        renderStudioUserRow(
          'Build an executive dashboard across Google Ads, DV360, and our BigQuery attribution table <code>marketing.q4_roas</code>.'
        ) +
        renderStudioAgentRow({
          bubbleHtml:
            'Rendered the cross-platform briefing on the canvas. BigQuery dry-run verified read-only <code>SELECT</code> at 1.8 GiB (under your 100 GiB cap). Click any column header in the canvas table to sort live.',
          tools: [
            renderToolCallDetails('Tool · googleads_customers_google_ads_search', {
              accounts: ['418-920-1104'],
              date_range: 'LAST_30_DAYS'
            }),
            renderToolCallDetails('Result · bigquery_execute_sql', {
              statement_type: 'SELECT',
              bytes_processed: '1.8 GiB',
              read_only_guard: 'passed'
            }),
            renderToolCallDetails('Tool · render_screen', {
              title: 'Q4 Executive Briefing',
              widgets: ['kpi_row', 'sortable_table']
            })
          ],
          usage: {
            tokens: '8,420 in · 910 out',
            cost: '$0.0391'
          }
        });

      if (studioState.canvasCleared) {
        canvasEl.innerHTML = renderStudioEmptyCanvas();
      } else if (studioState.canvasTabIdx === 1) {
        canvasEl.innerHTML =
          '<div class="canvas-card">' +
          '  <div class="canvas-card__header">' +
          '    <h3 class="canvas-card__title">BigQuery Read-Only Query · Dry-Run Verified</h3>' +
          '    <span class="canvas-card__sub">1.8 GiB scanned · limit 100 GiB</span>' +
          '  </div>' +
          '  <pre class="canvas-code-pre">' +
          escapeHtml(
            'SELECT\n  campaign_name,\n  platform,\n  SUM(impressions) AS impressions,\n  SAFE_DIVIDE(SUM(clicks), SUM(impressions)) AS ctr,\n  SAFE_DIVIDE(SUM(conv_value), SUM(spend)) AS attributed_roas\nFROM `marketing.q4_roas`\nWHERE event_date >= DATE_SUB(CURRENT_DATE(), INTERVAL 30 DAY)\nGROUP BY 1, 2\nORDER BY impressions DESC;'
          ) +
          '</pre>' +
          '</div>';
      } else {
        canvasEl.innerHTML =
          '<div class="kpi-row">' +
          '  <div class="kpi-tile"><div class="kpi-tile__label">Total Impressions</div><div class="kpi-tile__val">11.05M</div><div class="kpi-tile__delta">+14.2% MoM</div></div>' +
          '  <div class="kpi-tile"><div class="kpi-tile__label">Blended CTR</div><div class="kpi-tile__val">2.21%</div><div class="kpi-tile__delta">+0.34 pts</div></div>' +
          '  <div class="kpi-tile"><div class="kpi-tile__label">Attributed ROAS</div><div class="kpi-tile__val">4.6x</div><div class="kpi-tile__delta">BQ Verified</div></div>' +
          '</div>' +
          '<div class="canvas-card">' +
          '  <div class="canvas-card__header">' +
          '    <h3 class="canvas-card__title">Campaign Performance Breakdown</h3>' +
          '    <span class="canvas-card__sub">Sortable Table · Click any column header</span>' +
          '  </div>' +
          '  <div class="data-table-wrap">' +
          '    <table class="data-table">' +
          '      <thead><tr>' +
          sortBtn('campaign', 'Campaign', false) +
          sortBtn('platform', 'Platform', false) +
          sortBtn('impressions', 'Impr.', true) +
          sortBtn('ctr', 'CTR', true) +
          sortBtn('roas', 'ROAS', true) +
          '      </tr></thead>' +
          '      <tbody>' +
          rowsHtml +
          '      </tbody>' +
          '    </table>' +
          '  </div>' +
          '</div>';

        canvasEl.querySelectorAll('[data-sort-key]').forEach(function (btn) {
          btn.addEventListener('click', function () {
            var key = btn.getAttribute('data-sort-key');
            if (studioState.sortKey === key) {
              studioState.sortDir = studioState.sortDir === 'asc' ? 'desc' : 'asc';
            } else {
              studioState.sortKey = key;
              studioState.sortDir = key === 'campaign' || key === 'platform' ? 'asc' : 'desc';
            }
            renderStudioDemo();
          });
        });
      }
    }

    if (studioState.canvasCleared) {
      canvasEl.querySelectorAll('[data-restore-tab]').forEach(function (btn) {
        btn.addEventListener('click', function () {
          setStudioTab(btn.getAttribute('data-restore-tab'));
        });
      });
    }
  }

  function initStudioTabs() {
    var tabs = document.querySelectorAll('[data-demo-tab]');
    tabs.forEach(function (btn) {
      btn.addEventListener('click', function () {
        setStudioTab(btn.getAttribute('data-demo-tab'));
      });
    });

    var sessionSelect = document.getElementById('studio-demo-session');
    if (sessionSelect) {
      sessionSelect.addEventListener('change', function () {
        setStudioTab(sessionSelect.value);
      });
    }

    var settingsBtn = document.getElementById('studio-demo-settings-btn');
    if (settingsBtn) {
      settingsBtn.addEventListener('click', function () {
        var themeToggle = document.getElementById('theme-toggle');
        if (themeToggle) themeToggle.click();
      });
    }

    var refreshBtn = document.getElementById('studio-demo-refresh');
    if (refreshBtn) {
      refreshBtn.addEventListener('click', function () {
        studioState.confirmStatus = 'pending';
        studioState.selectedAnomaly = 'Nov 18';
        studioState.canvasCleared = false;
        studioState.canvasTabIdx = 0;
        renderStudioDemo();
      });
    }

    var exportBtn = document.getElementById('studio-demo-export');
    if (exportBtn) {
      exportBtn.addEventListener('click', function () {
        var spec = DEMO_JSON_SPECS[studioState.tab] || DEMO_JSON_SPECS.anomaly;
        copyText(spec).then(function () {
          var span = exportBtn.querySelector('span');
          if (!span) return;
          var prev = span.textContent;
          span.textContent = 'Copied ✓';
          window.setTimeout(function () {
            span.textContent = prev;
          }, 1500);
        });
      });
    }

    var clearBtn = document.getElementById('studio-demo-clear');
    if (clearBtn) {
      clearBtn.addEventListener('click', function () {
        studioState.canvasCleared = true;
        renderStudioDemo();
      });
    }

    renderStudioDemo();
  }

  /* --------------------------------------------------------------------------
   * 13-Toolset Ecosystem Filter
   * ----------------------------------------------------------------------- */
  function initToolsetFilter() {
    var btns = document.querySelectorAll('[data-toolset-filter]');
    var cards = document.querySelectorAll('[data-toolset-cat]');
    btns.forEach(function (btn) {
      btn.addEventListener('click', function () {
        var cat = btn.getAttribute('data-toolset-filter');
        btns.forEach(function (b) {
          b.setAttribute('aria-pressed', b === btn ? 'true' : 'false');
        });
        cards.forEach(function (card) {
          var cardCat = card.getAttribute('data-toolset-cat');
          var show = cat === 'all' || cardCat === cat;
          card.classList.toggle('is-hidden', !show);
        });
      });
    });
  }

  /* --------------------------------------------------------------------------
   * Interactive Token-Budget Visualizer (170k -> 20k)
   * ----------------------------------------------------------------------- */
  function initTokenLab() {
    var eagerBtn = document.getElementById('token-mode-eager');
    var lazyBtn = document.getElementById('token-mode-lazy');
    var segBase = document.getElementById('token-seg-base');
    var segReads = document.getElementById('token-seg-reads');
    var segWrites = document.getElementById('token-seg-writes');
    var totalEl = document.getElementById('token-total-readout');
    var noteEl = document.getElementById('token-mode-note');
    if (!eagerBtn || !lazyBtn || !segBase || !segReads || !segWrites) return;

    function setMode(mode) {
      var isLazy = mode === 'lazy';
      lazyBtn.setAttribute('aria-pressed', isLazy ? 'true' : 'false');
      eagerBtn.setAttribute('aria-pressed', isLazy ? 'false' : 'true');

      if (isLazy) {
        segBase.style.width = '5%';
        segReads.style.width = '12%';
        segWrites.style.width = '0%';
        if (totalEl) totalEl.textContent = '~20k tokens / turn (-88%)';
        if (noteEl) {
          noteEl.textContent =
            'Loads read-only reporting tools first and holds heavy campaign-editing tools back until you ask to make a change — cutting prompt bloat by 88%.';
        }
      } else {
        segBase.style.width = '5%';
        segReads.style.width = '12%';
        segWrites.style.width = '83%';
        if (totalEl) totalEl.textContent = '~170k tokens / turn';
        if (noteEl) {
          noteEl.textContent =
            'Loading every marketing API up front floods every single message with hundreds of unused editing tools, slowing responses and multiplying AI costs.';
        }
      }
    }

    eagerBtn.addEventListener('click', function () {
      setMode('eager');
    });
    lazyBtn.addEventListener('click', function () {
      setMode('lazy');
    });
    setMode('lazy');
  }

  /* --------------------------------------------------------------------------
   * Deploy Tabs & Clipboard Copy
   * ----------------------------------------------------------------------- */
  var DEPLOY_TARGETS = {
    local: {
      caption:
        'Launch the full AdSpace Agent web workspace locally at http://localhost:8000/app/ in seconds.',
      code:
        '# Configure .env from .env.sample (ADC + OAuth Web client)\n' +
        'gcloud auth application-default login\n' +
        'cargo run -- serve\n\n' +
        '# Inspect Discovery-derived tools & least-privilege OAuth scopes\n' +
        'cargo run -- list-tools all --scopes --sizes'
    },
    cloudrun: {
      caption:
        'Deploy a scalable, cloud-hosted workspace for your whole agency with automatic session and file storage.',
      code:
        '# Build container via cloudbuild.yaml and roll out Cloud Run service\n' +
        './deploy.sh\n\n' +
        '# Re-deploy existing :latest image with updated environment flags\n' +
        './deploy.sh --skip-build -- --update-env-vars ADMIN_EMAILS=you@example.com'
    },
    enterprise: {
      caption:
        'Register AdSpace Agent directly inside Gemini Enterprise with per-user Google Sign-In and rich visual cards.',
      code:
        '# Register/update agent on Gemini Enterprise with per-user OAuth\n' +
        './deploy.sh --gemini-enterprise \\\n' +
        '  --app-id YOUR_GEMINI_ENTERPRISE_APP_ID \\\n' +
        '  --auth-id adspace-oauth\n\n' +
        '# Deploy both Cloud Run Studio and Gemini Enterprise in one pass\n' +
        './deploy.sh --target all --app-id YOUR_GEMINI_ENTERPRISE_APP_ID --auth-id adspace-oauth'
    }
  };

  function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      return navigator.clipboard.writeText(text);
    }
    return new Promise(function (resolve, reject) {
      try {
        var ta = document.createElement('textarea');
        ta.value = text;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.opacity = '0';
        document.body.appendChild(ta);
        ta.select();
        document.execCommand('copy');
        document.body.removeChild(ta);
        resolve();
      } catch (err) {
        reject(err);
      }
    });
  }

  function initDeployTabs() {
    var tabs = document.querySelectorAll('[data-deploy-tab]');
    var captionEl = document.getElementById('deploy-code-caption');
    var preEl = document.getElementById('deploy-code-pre');
    var copyBtn = document.getElementById('deploy-copy-btn');
    var activeKey = 'local';

    function render(key) {
      activeKey = key;
      var data = DEPLOY_TARGETS[key] || DEPLOY_TARGETS.local;
      if (captionEl) captionEl.textContent = data.caption;
      if (preEl) {
        preEl.innerHTML = data.code
          .split('\n')
          .map(function (line) {
            var escaped = escapeHtml(line);
            return /^\s*#/.test(line)
              ? '<span class="code-comment">' + escaped + '</span>'
              : escaped;
          })
          .join('\n');
      }
      tabs.forEach(function (t) {
        t.setAttribute(
          'aria-selected',
          t.getAttribute('data-deploy-tab') === key ? 'true' : 'false'
        );
      });
    }

    tabs.forEach(function (btn) {
      btn.addEventListener('click', function () {
        render(btn.getAttribute('data-deploy-tab'));
      });
    });

    if (copyBtn) {
      copyBtn.addEventListener('click', function () {
        var data = DEPLOY_TARGETS[activeKey] || DEPLOY_TARGETS.local;
        copyText(data.code).then(function () {
          var prev = copyBtn.textContent;
          copyBtn.textContent = 'Copied';
          window.setTimeout(function () {
            copyBtn.textContent = prev;
          }, 1600);
        });
      });
    }

    render('local');
  }

  document.addEventListener('DOMContentLoaded', function () {
    initTheme();
    initScrollBehavior();
    initStudioTabs();
    initToolsetFilter();
    initTokenLab();
    initDeployTabs();
  });
})();
