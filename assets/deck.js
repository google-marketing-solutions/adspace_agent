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
      // Ignore storage restrictions on file:// origins.
    }
  }

  function applyTheme(theme) {
    if (theme === 'dark') {
      document.documentElement.setAttribute('data-theme', 'dark');
    } else {
      document.documentElement.removeAttribute('data-theme');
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
  }

  function toggleTheme() {
    var isDark = document.documentElement.getAttribute('data-theme') === 'dark';
    var next = isDark ? 'light' : 'dark';
    applyTheme(next);
    writeSavedTheme(next);
  }

  document.addEventListener('DOMContentLoaded', function () {
    initTheme();

    var slides = Array.prototype.slice.call(document.querySelectorAll('.slide'));
    var total = slides.length;
    if (!total) return;

    var prevBtn = document.getElementById('hud-prev');
    var nextBtn = document.getElementById('hud-next');
    var counterEl = document.getElementById('hud-counter');
    var sectionEl = document.getElementById('hud-section');
    var progressEl = document.getElementById('deck-progress');
    var overviewBtn = document.getElementById('hud-overview');
    var overviewModal = document.getElementById('deck-overview');
    var overviewClose = document.getElementById('overview-close');
    var overviewGrid = document.getElementById('overview-grid');
    var notesBtn = document.getElementById('hud-notes');
    var notesDrawer = document.getElementById('notes-drawer');
    var notesClose = document.getElementById('notes-close');
    var notesText = document.getElementById('notes-text');
    var themeBtn = document.getElementById('hud-theme');
    var printBtn = document.getElementById('hud-print');
    var fullscreenBtn = document.getElementById('hud-fullscreen');
    var stageEl = document.getElementById('deck-stage');

    var currentIndex = 0;

    function pad2(n) {
      return n < 10 ? '0' + n : String(n);
    }

    function parseHash() {
      var m = /^#slide-(\d+)$/.exec(window.location.hash || '');
      if (!m) return 0;
      var idx = parseInt(m[1], 10) - 1;
      if (isNaN(idx)) return 0;
      return Math.max(0, Math.min(total - 1, idx));
    }

    function buildProgressAndOverview() {
      if (progressEl) {
        progressEl.innerHTML = '';
        slides.forEach(function (slide, idx) {
          var seg = document.createElement('button');
          seg.type = 'button';
          seg.className = 'deck-progress__seg';
          seg.setAttribute(
            'aria-label',
            'Go to slide ' + (idx + 1) + ': ' + (slide.getAttribute('data-title') || '')
          );
          seg.addEventListener('click', function () {
            goTo(idx, true);
          });
          progressEl.appendChild(seg);
        });
      }

      if (overviewGrid) {
        overviewGrid.innerHTML = '';
        slides.forEach(function (slide, idx) {
          var card = document.createElement('button');
          card.type = 'button';
          card.className = 'overview-card';
          card.innerHTML =
            '<div class="overview-card__meta">' +
            '<span>' +
            pad2(idx + 1) +
            ' / ' +
            pad2(total) +
            '</span>' +
            '<span>' +
            (slide.getAttribute('data-kicker') || '') +
            '</span>' +
            '</div>' +
            '<div class="overview-card__title">' +
            (slide.getAttribute('data-title') || 'Slide ' + (idx + 1)) +
            '</div>';
          card.addEventListener('click', function () {
            goTo(idx, true);
            setOverviewOpen(false);
          });
          overviewGrid.appendChild(card);
        });
      }
    }

    function updateNotes() {
      if (!notesText) return;
      var slide = slides[currentIndex];
      notesText.textContent =
        (slide && slide.getAttribute('data-notes')) || 'No speaker notes for this slide.';
    }

    function goTo(idx, updateHash) {
      currentIndex = Math.max(0, Math.min(total - 1, idx));

      slides.forEach(function (slide, i) {
        var active = i === currentIndex;
        slide.classList.toggle('is-active', active);
        slide.setAttribute('aria-hidden', active ? 'false' : 'true');
      });

      if (counterEl) {
        counterEl.textContent = pad2(currentIndex + 1) + ' / ' + pad2(total);
      }
      if (sectionEl) {
        sectionEl.textContent =
          slides[currentIndex].getAttribute('data-kicker') || 'AdSpace Agent';
      }
      if (prevBtn) prevBtn.disabled = currentIndex === 0;
      if (nextBtn) nextBtn.disabled = currentIndex === total - 1;

      if (progressEl) {
        Array.prototype.forEach.call(progressEl.children, function (seg, i) {
          seg.classList.toggle('is-active', i === currentIndex);
        });
      }

      if (overviewGrid) {
        Array.prototype.forEach.call(overviewGrid.children, function (card, i) {
          card.classList.toggle('is-current', i === currentIndex);
        });
      }

      updateNotes();

      if (updateHash) {
        var targetHash = '#slide-' + (currentIndex + 1);
        if (window.location.hash !== targetHash) {
          try {
            window.history.replaceState(null, '', targetHash);
          } catch (_) {
            window.location.hash = targetHash;
          }
        }
      }
    }

    function setOverviewOpen(open) {
      if (!overviewModal || !overviewBtn) return;
      overviewModal.hidden = !open;
      overviewBtn.classList.toggle('is-on', open);
      overviewBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    }

    function setNotesOpen(open) {
      if (!notesDrawer || !notesBtn) return;
      notesDrawer.hidden = !open;
      notesBtn.classList.toggle('is-on', open);
      notesBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    }

    function toggleFullscreen() {
      if (!document.fullscreenElement) {
        if (document.documentElement.requestFullscreen) {
          document.documentElement.requestFullscreen().catch(function () {});
        }
      } else if (document.exitFullscreen) {
        document.exitFullscreen().catch(function () {});
      }
    }

    if (prevBtn) {
      prevBtn.addEventListener('click', function () {
        goTo(currentIndex - 1, true);
      });
    }
    if (nextBtn) {
      nextBtn.addEventListener('click', function () {
        goTo(currentIndex + 1, true);
      });
    }
    if (overviewBtn) {
      overviewBtn.addEventListener('click', function () {
        setOverviewOpen(overviewModal.hidden);
      });
    }
    if (overviewClose) {
      overviewClose.addEventListener('click', function () {
        setOverviewOpen(false);
      });
    }
    if (notesBtn) {
      notesBtn.addEventListener('click', function () {
        setNotesOpen(notesDrawer.hidden);
      });
    }
    if (notesClose) {
      notesClose.addEventListener('click', function () {
        setNotesOpen(false);
      });
    }
    if (themeBtn) {
      themeBtn.addEventListener('click', toggleTheme);
    }
    if (printBtn) {
      printBtn.addEventListener('click', function () {
        setOverviewOpen(false);
        setNotesOpen(false);
        window.print();
      });
    }
    if (fullscreenBtn) {
      fullscreenBtn.addEventListener('click', toggleFullscreen);
    }

    document.addEventListener('keydown', function (e) {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      var tag = (e.target && e.target.tagName) || '';
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;

      if (e.key === 'Escape') {
        if (overviewModal && !overviewModal.hidden) {
          setOverviewOpen(false);
          return;
        }
        if (notesDrawer && !notesDrawer.hidden) {
          setNotesOpen(false);
          return;
        }
      }

      if (overviewModal && !overviewModal.hidden) return;

      switch (e.key) {
        case 'ArrowRight':
        case 'PageDown':
        case ' ':
          e.preventDefault();
          goTo(currentIndex + 1, true);
          break;
        case 'ArrowLeft':
        case 'PageUp':
          e.preventDefault();
          goTo(currentIndex - 1, true);
          break;
        case 'Home':
          e.preventDefault();
          goTo(0, true);
          break;
        case 'End':
          e.preventDefault();
          goTo(total - 1, true);
          break;
        case 'g':
        case 'G':
          e.preventDefault();
          setOverviewOpen(overviewModal ? overviewModal.hidden : false);
          break;
        case 'n':
        case 'N':
          e.preventDefault();
          setNotesOpen(notesDrawer ? notesDrawer.hidden : false);
          break;
        case 't':
        case 'T':
          e.preventDefault();
          toggleTheme();
          break;
        case 'f':
        case 'F':
          e.preventDefault();
          toggleFullscreen();
          break;
        case 'p':
        case 'P':
          e.preventDefault();
          window.print();
          break;
        default:
          break;
      }
    });

    window.addEventListener('hashchange', function () {
      goTo(parseHash(), false);
    });

    // Touch swipe support on stage
    if (stageEl) {
      var touchStartX = null;
      stageEl.addEventListener(
        'touchstart',
        function (e) {
          if (e.changedTouches && e.changedTouches[0]) {
            touchStartX = e.changedTouches[0].clientX;
          }
        },
        { passive: true }
      );
      stageEl.addEventListener(
        'touchend',
        function (e) {
          if (touchStartX === null || !e.changedTouches || !e.changedTouches[0]) return;
          var dx = e.changedTouches[0].clientX - touchStartX;
          touchStartX = null;
          if (Math.abs(dx) > 48) {
            if (dx < 0) goTo(currentIndex + 1, true);
            else goTo(currentIndex - 1, true);
          }
        },
        { passive: true }
      );
    }

    buildProgressAndOverview();
    goTo(parseHash(), Boolean(window.location.hash));
  });
})();
