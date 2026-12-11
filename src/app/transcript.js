// Copyright 2026 Google LLC
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

// ---------------------------------------------------------------------------
// Transcript & Canvas Rendering
// ---------------------------------------------------------------------------

import { closePopover, openPopover, showToast, style } from "./dom.js";
import { formatExactInt, formatUsdShort, initialsOf } from "./format.js";
import { APP_NAME, els, prefs, state } from "./state.js";
import { parseMarkdownBlocksInto } from "./markdown.js";
import { animateCounter } from "./usage/counter.js";
import { cachedEventUsage, isUserEvent, usageGeneration } from "./usage/telemetry.js";
import { applyPreferences } from "./prefs.js";
import { showModalOverlay } from "./adk-ui/modal.js";
import {
  buildArtifactSurfaceCard,
  buildStandaloneA2uiCards,
  buildStandaloneCards,
  classifyUiResponse,
  extractPartArtifact,
  extractUiResponse,
  inferArtifactKind,
} from "./adk-ui/index.js";
import {
  extractDrawnEnvelope,
  extractToolCallName,
  isUiToolName,
  reconstructSurfacesFromEvents,
} from "./adk-ui/a2ui.js";
import {
  buildEventConfirmationMap,
  decideApproval,
  isBoilerplateConfirmationText,
} from "./approvals.js";
import { updateSessionUsageUi } from "./usage/session-usage.js";

const INTERNAL_ARTIFACT_NAMES = new Set(["cm360_campaign_payload.json"]);

export const artifactUrl = (filename) => {
  if (!filename || typeof filename !== "string") return null;
  const sessionId = state.activeSession?.id;
  const userId =
    state.activeSession?.user_id ||
    state.activeSession?.userId ||
    state.currentUser?.id;
  const appName =
    state.activeSession?.app_name ||
    state.activeSession?.appName ||
    APP_NAME;
  if (!sessionId || !userId) return null;
  return `/api/sessions/${encodeURIComponent(appName)}/${encodeURIComponent(userId)}/${encodeURIComponent(sessionId)}/artifacts/${encodeURIComponent(filename)}`;
};

export const sessionArtifactNames = new Set();

export const resolveArtifactUrl = (candidate) => {
  if (!candidate || typeof candidate !== "string") return null;
  const trimmed = candidate.trim();
  if (!trimmed || INTERNAL_ARTIFACT_NAMES.has(trimmed)) return null;
  if (
    sessionArtifactNames.has(trimmed) ||
    /^generated_(?:image|video)_[0-9a-f]{16,64}\.[a-z0-9]{2,5}$/i.test(trimmed)
  ) {
    return artifactUrl(trimmed);
  }
  return null;
};

export const extractEventArtifacts = (ev) => {
  const out = [];
  const seen = new Set();
  const parts = Array.isArray(ev?.content?.parts) ? ev.content.parts : [];
  for (const part of parts) {
    const art = extractPartArtifact(part);
    if (art && !INTERNAL_ARTIFACT_NAMES.has(art.filename) && !seen.has(art.filename)) {
      seen.add(art.filename);
      out.push(art);
    }
  }
  const delta = ev?.actions?.artifact_delta || ev?.actions?.artifactDelta;
  if (delta && typeof delta === "object") {
    for (const rawName of Object.keys(delta)) {
      const filename = String(rawName || "").trim();
      if (!filename || INTERNAL_ARTIFACT_NAMES.has(filename)) continue;
      sessionArtifactNames.add(filename);
      if (!isUserEvent(ev) && !seen.has(filename)) {
        seen.add(filename);
        const inferred = inferArtifactKind(filename);
        out.push({
          filename,
          kind: inferred.kind,
          icon: inferred.icon,
          title: inferred.defaultTitle,
          toolName: "",
          mimeType: null,
        });
      }
    }
  }
  for (const art of out) {
    sessionArtifactNames.add(art.filename);
  }
  return out;
};

export const isPlainTextPart = (part) =>
  part &&
  typeof part.text === "string" &&
  !part.thinking &&
  !part.functionCall &&
  !part.function_call &&
  !part.functionResponse &&
  !part.function_response &&
  !part.inlineData &&
  !part.inline_data;

export const coalesceParts = (parts) => {
  const out = [];
  for (const part of Array.isArray(parts) ? parts : []) {
    if (!part || typeof part !== "object") continue;
    if (isPlainTextPart(part)) {
      const last = out[out.length - 1];
      if (last && isPlainTextPart(last)) {
        last.text += part.text;
        continue;
      }
    } else if (typeof part.thinking === "string") {
      const last = out[out.length - 1];
      if (last && typeof last.thinking === "string" && !isPlainTextPart(last)) {
        last.thinking += part.thinking;
        continue;
      }
    }
    out.push({ ...part });
  }
  return out;
};

export const extractConcatenatedText = (parts) =>
  (Array.isArray(parts) ? parts : [])
    .map((p) => (typeof p?.text === "string" ? p.text : ""))
    .join("");

export const mergeStreamedEvent = (prev, incoming) => {
  const prevParts = Array.isArray(prev?.content?.parts) ? prev.content.parts : [];
  const nextParts = Array.isArray(incoming?.content?.parts) ? incoming.content.parts : [];
  const mergedUsage =
    incoming?.usage_metadata ??
    incoming?.usageMetadata ??
    prev?.usage_metadata ??
    prev?.usageMetadata ??
    null;

  if (incoming.partial) {
    return {
      ...prev,
      ...incoming,
      usage_metadata: mergedUsage,
      content: {
        ...(prev?.content || {}),
        ...(incoming?.content || {}),
        parts: coalesceParts([...prevParts, ...nextParts]),
      },
    };
  }

  const contentComplete = incoming?.provider_metadata?.content_complete === true;
  const prevText = extractConcatenatedText(prevParts);
  const nextText = extractConcatenatedText(nextParts);

  let finalParts;
  if (nextParts.length === 0 && prevParts.length > 0) {
    finalParts = coalesceParts(prevParts);
  } else if (
    prev?.partial &&
    !contentComplete &&
    prevText &&
    (!nextText || !nextText.startsWith(prevText))
  ) {
    finalParts = coalesceParts([...prevParts, ...nextParts]);
  } else {
    finalParts = coalesceParts(nextParts);
  }

  return {
    ...prev,
    ...incoming,
    usage_metadata: mergedUsage,
    partial: false,
    content: {
      ...(prev?.content || {}),
      ...(incoming?.content || {}),
      parts: finalParts,
    },
  };
};

export const shownOverlayIds = new Set();
let overlayTriggersById = new Map();
let eventPartSurfaces = new Map();

export const rebuildFromSessionEvents = (
  events,
  { forceCanvas = false, suppressOverlays = false } = {}
) => {
  state.currentEvents = Array.isArray(events) ? events : [];
  sessionArtifactNames.clear();
  const prevSurfaceSig = state.canvasSurfaces
    .map((s) => `${s.id}@${s.renderSig || ""}`)
    .join("|");
  const existingById = new Map(state.canvasSurfaces.map((s) => [s.id, s]));
  const nextSurfaces = [];
  const nextOverlays = new Map();

  const { liveEntries, partToSurfaceId } = reconstructSurfacesFromEvents(state.currentEvents);
  eventPartSurfaces = partToSurfaceId;

  for (const entry of liveEntries) {
    if (entry.kind === "a2ui") {
      const prev = existingById.get(entry.id);
      if (prev && prev.renderSig === entry.renderSig) {
        nextSurfaces.push(prev);
      } else {
        const built = buildStandaloneA2uiCards(entry);
        if (built.cards.length > 0) {
          nextSurfaces.push({
            id: entry.id,
            version: entry.version,
            renderSig: entry.renderSig,
            title: built.title,
            raw: entry.raw,
            cards: built.cards,
          });
        }
      }
      continue;
    }

    const ev = entry.ev;
    const evKey = ev?.id || entry.id;
    const overlayKey = `${state.activeSession?.id || "anon"}:${evKey}:${entry.id}`;
    const classified = classifyUiResponse({ name: entry.toolName }, entry.legacyResp);

    if (classified.toasts.length > 0) {
      const toastKey = `toast:${overlayKey}`;
      if (suppressOverlays) {
        shownOverlayIds.add(toastKey);
      } else if (!ev?.partial && !shownOverlayIds.has(toastKey)) {
        shownOverlayIds.add(toastKey);
        classified.toasts.forEach(showToast);
      }
    }

    if (classified.kind === "toast") {
      continue;
    }

    if (classified.kind === "modal") {
      const modalKey = `modal:${overlayKey}`;
      nextOverlays.set(entry.id, {
        id: entry.id,
        title: classified.modal?.title || "Dialog",
        cta: "Open Modal",
        icon: "dialogs",
        onOpen: () => showModalOverlay(classified.modal),
      });
      if (suppressOverlays) {
        shownOverlayIds.add(modalKey);
      } else if (!ev?.partial && !shownOverlayIds.has(modalKey)) {
        shownOverlayIds.add(modalKey);
        showModalOverlay(classified.modal);
      }
      continue;
    }

    if (classified.kind === "confirm") {
      const confirmKey = `confirm:${overlayKey}`;
      nextOverlays.set(entry.id, {
        id: entry.id,
        title: classified.confirmCard?.title || "Confirm Action",
        cta: "Review",
        icon: "help",
        onOpen: () => showModalOverlay(classified.confirmCard, { isConfirm: true }),
      });
      if (suppressOverlays) {
        shownOverlayIds.add(confirmKey);
      } else if (!ev?.partial && !shownOverlayIds.has(confirmKey)) {
        shownOverlayIds.add(confirmKey);
        showModalOverlay(classified.confirmCard, { isConfirm: true });
      }
      continue;
    }

    const prev = existingById.get(entry.id);
    if (prev && prev.renderSig === entry.renderSig) {
      nextSurfaces.push(prev);
    } else {
      const built = buildStandaloneCards(classified.uiResp, classified.toolName);
      if (built.cards.length > 0) {
        nextSurfaces.push({
          id: entry.id,
          renderSig: entry.renderSig,
          title: built.title,
          raw: classified.uiResp,
          cards: built.cards,
        });
      }
    }
  }

  state.currentEvents.forEach((ev, idx) => {
    const eventArtifacts = extractEventArtifacts(ev);
    eventArtifacts.forEach((art, artIdx) => {
      const surfaceId = `surface-artifact-${ev.id || idx}-${artIdx}`;
      const url = artifactUrl(art.filename);
      const renderSig = `artifact:${url || ""}:${art.filename}`;
      const prev = existingById.get(surfaceId);
      if (prev && prev.renderSig === renderSig) {
        nextSurfaces.push(prev);
      } else {
        const built = buildArtifactSurfaceCard(art, url);
        if (built.cards.length > 0) {
          nextSurfaces.push({
            id: surfaceId,
            renderSig,
            title: built.title,
            icon: art.icon,
            filename: art.filename,
            artifactUrl: url,
            raw: {
              type: "artifact",
              filename: art.filename,
              kind: art.kind,
              url,
              toolName: art.toolName || undefined,
            },
            cards: built.cards,
          });
        }
      }
    });
  });

  const changedSurface = nextSurfaces.findLast((s) => {
    const prev = existingById.get(s.id);
    return !prev || prev.renderSig !== s.renderSig;
  });
  if (!suppressOverlays && prefs.canvasMode === "focused" && changedSurface) {
    state.activeSurfaceId = changedSurface.id;
  }

  state.canvasSurfaces = nextSurfaces;
  overlayTriggersById = nextOverlays;
  const nextSurfaceSig = state.canvasSurfaces
    .map((s) => `${s.id}@${s.renderSig || ""}`)
    .join("|");

  renderTranscript();
  if (forceCanvas || prevSurfaceSig !== nextSurfaceSig) {
    renderCanvas();
  }
};

export const focusSurfaceOnCanvas = (surfaceId) => {
  state.activeSurfaceId = surfaceId;
  prefs.canvasMode = "focused";
  applyPreferences({ rerender: false });
  renderCanvas();
  const target = document.querySelector(`[data-surface-id="${CSS.escape(surfaceId)}"]`);
  if (target) {
    target.scrollIntoView({ behavior: "smooth", block: "start" });
  }
};

export const createAvatarElement = (isUser, authorLabel) => {
  const avatar = document.createElement("span");
  avatar.className = `avatar ${isUser ? "avatar-user" : "avatar-agent"}`;
  avatar.title = authorLabel;
  if (isUser) {
    if (state.currentUser?.picture) {
      const img = document.createElement("img");
      img.src = state.currentUser.picture;
      img.alt = authorLabel;
      img.referrerPolicy = "no-referrer";
      img.onerror = () => {
        avatar.textContent = initialsOf(authorLabel);
      };
      avatar.appendChild(img);
    } else {
      avatar.textContent = initialsOf(authorLabel);
    }
  } else {
    avatar.innerHTML = `<svg viewBox="0 0 36 36" fill="none" aria-hidden="true"><path d="M18 17L32 24.5L18 32L4 24.5L18 17Z" fill="#00BC2C"/><path d="M18 10L32 17.5L18 25L4 17.5L18 10Z" fill="#0070D4" fill-opacity="0.88"/><path d="M18 3L32 10.5L18 18L4 10.5L18 3Z" fill="#BCD8EC" fill-opacity="0.86"/></svg>`;
  }
  return avatar;
};

export const parseUiEventMessage = (text) => {
  if (typeof text !== "string" || !text.startsWith("[UI Event:")) return null;
  const match = text.match(/^\[UI Event:\s*([^\]]+)\]\s*(?:\r?\n|$)([\s\S]*)$/);
  if (!match) return null;
  const eventType = match[1].trim();
  const rest = match[2] || "";
  let action = "";
  const fields = [];
  let inData = false;
  for (const rawLine of rest.split(/\r?\n/)) {
    if (!rawLine.trim()) continue;
    if (!inData && rawLine.startsWith("Action:")) {
      action = rawLine.slice("Action:".length).trim();
      continue;
    }
    if (!inData && rawLine.trim() === "Data:") {
      inData = true;
      continue;
    }
    const kv = rawLine.match(/^\s*([^:]+):\s*(.*)$/);
    if (kv) {
      fields.push({ key: kv[1].trim(), value: kv[2].trim() });
    }
  }
  return { eventType, action, fields };
};

export const renderUiEventInto = (container, parsed) => {
  container.replaceChildren();
  const wrap = document.createElement("div");
  wrap.className = "ui-event-card";

  const header = document.createElement("div");
  header.className = "ui-event-header";

  const badge = document.createElement("span");
  badge.className = "ui-event-badge";
  const icon = document.createElement("span");
  icon.className = "google-symbols";
  icon.setAttribute("aria-hidden", "true");
  icon.textContent = /form/i.test(parsed.eventType) ? "fact_check" : "ads_click";
  const title = document.createElement("span");
  title.className = "ui-event-title";
  title.textContent = parsed.eventType;
  badge.append(icon, title);
  header.appendChild(badge);

  if (parsed.action) {
    const actionCode = document.createElement("code");
    actionCode.className = "ui-event-action";
    actionCode.textContent = parsed.action;
    header.appendChild(actionCode);
  }
  wrap.appendChild(header);

  if (parsed.fields.length > 0) {
    const grid = document.createElement("div");
    grid.className = "ui-event-fields";
    for (const f of parsed.fields) {
      const row = document.createElement("div");
      row.className = "ui-event-field";
      const keyEl = document.createElement("span");
      keyEl.className = "ui-event-key";
      keyEl.textContent = f.key;
      const valEl = document.createElement("code");
      valEl.className = "ui-event-val";
      valEl.textContent = f.value || "—";
      row.append(keyEl, valEl);
      grid.appendChild(row);
    }
    wrap.appendChild(grid);
  }

  container.appendChild(wrap);
};

export const updateUsageFooter = (parentEl, { isUser, usage }) => {
  const usageSig =
    !isUser && usage && prefs.showMessageUsage
      ? `${usage.totalTokens}:${usage.inputTokens}:${usage.outputTokens}:${usage.thinkingTokens}:${usage.cacheReadTokens}:${prefs.showCost ? usage.totalCost.toFixed(6) : "nocost"}`
      : "";
  if (parentEl.dataset.usageSig === usageSig) return;
  parentEl.dataset.usageSig = usageSig;

  let usageEl = parentEl.querySelector(":scope > .message-usage");
  if (usageSig && usage) {
    if (!usageEl) {
      usageEl = document.createElement("button");
      usageEl.type = "button";
      usageEl.className = "message-usage";
      usageEl.setAttribute("aria-haspopup", "dialog");
      if (els.sessionUsagePopover?.id) usageEl.setAttribute("aria-controls", els.sessionUsagePopover.id);
      usageEl.addEventListener("click", (e) => {
        e.stopPropagation();
        if (els.sessionUsagePopover && prefs.showSessionUsage) {
          closePopover(els.settingsBtn, els.settingsMenu);
          closePopover(els.userBtn, els.userMenu);
          updateSessionUsageUi();
          openPopover(els.sessionUsageBtn, els.sessionUsagePopover);
        }
      });
      parentEl.appendChild(usageEl);
    }
    let leftSpan = usageEl.querySelector(":scope > .message-usage-tokens");
    if (!leftSpan) {
      leftSpan = document.createElement("span");
      leftSpan.className = "message-usage-tokens";
      usageEl.prepend(leftSpan);
    }
    animateCounter(
      leftSpan,
      usage.totalTokens,
      (v) => {
        const r = usage.totalTokens > 0 ? v / usage.totalTokens : 1;
        const detailParts = [
          `${formatExactInt(usage.inputTokens * r)} in`,
          `${formatExactInt(usage.outputTokens * r)} out`,
        ];
        if (usage.thinkingTokens > 0) {
          detailParts.push(`${formatExactInt(usage.thinkingTokens * r)} thinking`);
        }
        if (usage.cacheReadTokens > 0) {
          detailParts.push(`${formatExactInt(usage.cacheReadTokens * r)} cached`);
        }
        return `${formatExactInt(v)} tok (${detailParts.join(" · ")})`;
      },
      {
        formatSig: `${usage.inputTokens}:${usage.outputTokens}:${usage.thinkingTokens}:${usage.cacheReadTokens}`,
      }
    );
    usageEl.title = `gen_ai.request.model=${usage.model} · gen_ai.usage.input_tokens=${usage.inputTokens} · gen_ai.usage.output_tokens=${usage.outputTokens} · gen_ai.usage.total_tokens=${usage.totalTokens}`;
    let rightSpan = usageEl.querySelector(":scope > .message-usage-cost");
    if (prefs.showCost) {
      if (!rightSpan) {
        rightSpan = document.createElement("span");
        rightSpan.className = "message-usage-cost";
        usageEl.appendChild(rightSpan);
      }
      animateCounter(rightSpan, usage.totalCost, formatUsdShort);
    } else if (rightSpan) {
      rightSpan.remove();
    }
  } else if (usageEl) {
    usageEl.remove();
  }
};

export const updateMessageArticle = (
  article,
  { isUser, partial, textContent, visibleTools, usage }
) => {
  // 1. Streaming indicator: three dots that trail the text, so the text does
  //    not shift when the stream ends. Appended, never prepended.
  let st = article.querySelector(":scope > .streaming-tag");
  if (partial) {
    if (!st) {
      st = document.createElement("div");
      st.className = "streaming-tag";
      st.setAttribute("role", "img");
      st.setAttribute("aria-label", "Agent is responding");
      st.append(
        document.createElement("span"),
        document.createElement("span"),
        document.createElement("span")
      );
      article.append(st);
    }
  } else if (st) {
    st.remove();
  }

  // 2. Message text container (updated in place only when text changed)
  let textEl = article.querySelector(":scope > .message-text");
  if (textContent) {
    if (!textEl) {
      textEl = document.createElement("div");
      textEl.className = "message-text adk-ui-md";
      article.prepend(textEl);
    }
    const renderKey = `${textContent}\u0000${sessionArtifactNames.size}`;
    if (textEl._renderedText !== renderKey) {
      textEl._renderedText = renderKey;
      const parsedUiEvent = isUser ? parseUiEventMessage(textContent) : null;
      if (parsedUiEvent) {
        article.classList.add("message-ui-event");
        textEl.classList.add("message-text-ui-event");
        renderUiEventInto(textEl, parsedUiEvent);
      } else {
        article.classList.remove("message-ui-event");
        textEl.classList.remove("message-text-ui-event");
        if (isUser) {
          textEl.textContent = textContent;
        } else {
          textEl.replaceChildren();
          parseMarkdownBlocksInto(textEl, textContent, { resolveArtifactUrl });
        }
      }
    }
  } else {
    article.classList.remove("message-ui-event");
    if (textEl) textEl.remove();
  }

  // Clear any legacy usage footer inside bubble
  const legacyUsage = article.querySelector(":scope > .message-usage");
  if (legacyUsage) legacyUsage.remove();
};

// Serialised tool parts are compared on every render; loaded events keep
// the same part objects, so memoise the JSON per object.
export const toolPartSigCache = new WeakMap();
export const toolPartSig = (tp) => {
  if (!tp || typeof tp !== "object") return String(tp);
  let sig = toolPartSigCache.get(tp);
  if (sig === undefined) {
    sig = JSON.stringify(tp);
    toolPartSigCache.set(tp, sig);
  }
  return sig;
};

const CONFIRMATION_BADGES = {
  pending: { label: "Confirmation required", icon: "shield", note: "" },
  approved: { label: "Approved", icon: "check_circle", note: "Approved — execution allowed." },
  rejected: { label: "Denied", icon: "cancel", note: "Denied by user." },
  cancelled: { label: "Cancelled", icon: "cancel", note: "Confirmation cancelled." },
  expired: { label: "Expired", icon: "schedule", note: "Approval expired before execution." },
  responded: { label: "Answered", icon: "check_circle", note: "Confirmation answered." },
};

const renderConfirmationCard = (confirmation) => {
  const { toolName, args, summary, decisionState, approval } = confirmation;
  const meta = CONFIRMATION_BADGES[decisionState] || CONFIRMATION_BADGES.pending;
  const isSubmitting = Boolean(
    approval?.id && state.submittingApprovalIds.has(approval.id)
  );

  const card = document.createElement("section");
  card.className = `tool-confirm-card tool-confirm-card--${decisionState}`;
  card.setAttribute("aria-label", `Confirmation for ${toolName}`);

  const header = document.createElement("div");
  header.className = "tool-confirm-header";

  const titleWrap = document.createElement("div");
  titleWrap.className = "tool-confirm-title-wrap";
  const icon = document.createElement("span");
  icon.className = "google-symbols tool-confirm-icon";
  icon.setAttribute("aria-hidden", "true");
  icon.textContent = meta.icon;
  const toolEl = document.createElement("code");
  toolEl.className = "tool-confirm-tool";
  toolEl.textContent = toolName;
  titleWrap.append(icon, toolEl);

  const badge = document.createElement("span");
  badge.className = "tool-confirm-badge";
  badge.textContent = meta.label;
  header.append(titleWrap, badge);
  card.appendChild(header);

  const defaultSummary = `Tool '${toolName}' requires confirmation`;
  const altSummary = `Approve a call to '${toolName}'`;
  if (summary && summary !== defaultSummary && summary !== altSummary) {
    const summaryEl = document.createElement("p");
    summaryEl.className = "tool-confirm-summary";
    summaryEl.textContent = summary;
    card.appendChild(summaryEl);
  }

  const details = document.createElement("details");
  details.className = "tool-confirm-args";
  details.open = decisionState === "pending";
  const argsSummary = document.createElement("summary");
  argsSummary.textContent = "Arguments";
  const pre = document.createElement("pre");
  pre.textContent = JSON.stringify(args ?? {}, null, 2);
  details.append(argsSummary, pre);
  card.appendChild(details);

  if (decisionState === "pending") {
    const actions = document.createElement("div");
    actions.className = "tool-confirm-actions";
    if (approval?.id) {
      const approveBtn = document.createElement("button");
      approveBtn.type = "button";
      approveBtn.className = "button button--primary tool-confirm-btn";
      approveBtn.disabled = Boolean(state.isRunning || isSubmitting);
      const approveLabel = document.createElement("span");
      approveLabel.className = "button__label";
      approveLabel.textContent = isSubmitting ? "Submitting…" : "Approve & Run";
      approveBtn.appendChild(approveLabel);
      approveBtn.addEventListener("click", () => decideApproval(approval, "approve"));

      const denyBtn = document.createElement("button");
      denyBtn.type = "button";
      denyBtn.className = "button button--protected tool-confirm-btn";
      denyBtn.disabled = Boolean(state.isRunning || isSubmitting);
      const denyLabel = document.createElement("span");
      denyLabel.className = "button__label";
      denyLabel.textContent = "Deny";
      denyBtn.appendChild(denyLabel);
      denyBtn.addEventListener("click", () => decideApproval(approval, "reject"));

      actions.append(approveBtn, denyBtn);
    } else {
      const hint = document.createElement("span");
      hint.className = "tool-confirm-note";
      hint.textContent = "Loading approval details…";
      actions.appendChild(hint);
    }
    card.appendChild(actions);
  } else if (meta.note) {
    const noteEl = document.createElement("div");
    noteEl.className = "tool-confirm-note";
    noteEl.textContent = meta.note;
    card.appendChild(noteEl);
  }

  return card;
};

export const updateMessageCol = (col, item) => {
  const hasBubble = item.partial || Boolean(item.textContent);
  let article = col.querySelector(":scope > article.message");

  if (hasBubble) {
    if (!article) {
      article = document.createElement("article");
      article.className = `message ${item.isUser ? "message-user" : "message-agent"}`;
      col.prepend(article);
    }
    updateMessageArticle(article, item);
  } else if (article) {
    article.remove();
  }

  // Tool calls live outside the chat bubble as soft-gray pills
  const toolSigs = item.visibleTools.map(toolPartSig);
  const toolsSig = toolSigs.join("\u0001");
  if (col.dataset.toolsSig !== toolsSig) {
    col.dataset.toolsSig = toolsSig;
    let toolGroup = col.querySelector(":scope > .chat-tool-calls");
    if (item.visibleTools.length === 0) {
      if (toolGroup) toolGroup.remove();
    } else {
      if (!toolGroup) {
        toolGroup = document.createElement("div");
        toolGroup.className = "chat-tool-calls";
        const beforeEl =
          col.querySelector(":scope > .chat-canvas-buttons") ||
          col.querySelector(":scope > .message-usage");
        if (beforeEl) {
          col.insertBefore(toolGroup, beforeEl);
        } else {
          col.appendChild(toolGroup);
        }
      }
      // Reconcile by position: keep an unchanged <details> (so its open
      // state survives) and only build the ones that are new or changed.
      const existing = Array.from(toolGroup.children);
      item.visibleTools.forEach((tp, i) => {
        const sig = toolSigs[i];
        const prevEl = existing[i];
        if (prevEl && prevEl._toolSig === sig) return;
        const details = document.createElement("details");
        details.className = "tool-call";
        details._toolSig = sig;
        const summary = document.createElement("summary");
        const isResp = "functionResponse" in tp || "function_response" in tp;
        const name =
          tp.name ||
          tp.functionCall?.name ||
          tp.function_call?.name ||
          tp.functionResponse?.name ||
          tp.function_response?.name ||
          "tool";
        summary.textContent = isResp ? `Result · ${name}` : `Tool · ${name}`;
        const pre = document.createElement("pre");
        pre.textContent = JSON.stringify(tp, null, 2);
        const art = extractPartArtifact(tp);
        const artUrl = art ? artifactUrl(art.filename) : null;
        if (art && artUrl) {
          const artBar = document.createElement("div");
          artBar.className = "tool-call-artifact";

          const nameLink = document.createElement("a");
          nameLink.className = "tool-call-artifact-name";
          nameLink.href = artUrl;
          nameLink.target = "_blank";
          nameLink.rel = "noreferrer";
          const icon = document.createElement("span");
          icon.className = "google-symbols";
          icon.setAttribute("aria-hidden", "true");
          icon.textContent = art.icon || "description";
          const code = document.createElement("code");
          code.textContent = art.filename;
          nameLink.append(icon, code);

          const actions = document.createElement("div");
          actions.className = "tool-call-artifact-actions";

          const matchingSurface = state.canvasSurfaces.find((s) => s.filename === art.filename);
          if (matchingSurface) {
            const canvasBtn = document.createElement("button");
            canvasBtn.type = "button";
            canvasBtn.className = "tool-call-artifact-btn";
            canvasBtn.textContent = "View on Canvas";
            canvasBtn.addEventListener("click", () => focusSurfaceOnCanvas(matchingSurface.id));
            actions.appendChild(canvasBtn);
          }

          const openLink = document.createElement("a");
          openLink.className = "tool-call-artifact-btn";
          openLink.href = artUrl;
          openLink.target = "_blank";
          openLink.rel = "noreferrer";
          openLink.textContent = "Open ↗";

          const dlLink = document.createElement("a");
          dlLink.className = "tool-call-artifact-btn";
          dlLink.href = artUrl;
          dlLink.download = art.filename;
          dlLink.textContent = "Download";

          actions.append(openLink, dlLink);
          artBar.append(nameLink, actions);
          details.append(summary, artBar, pre);
        } else {
          details.append(summary, pre);
        }
        if (prevEl) {
          toolGroup.replaceChild(details, prevEl);
        } else {
          toolGroup.appendChild(details);
        }
      });
      while (toolGroup.children.length > item.visibleTools.length) {
        toolGroup.lastElementChild.remove();
      }
    }
  }

  // Write API tool confirmation card (pending Approve/Deny or settled outcome)
  const conf = item.confirmation;
  const confirmSig = conf
    ? JSON.stringify([
        conf.eventId,
        conf.decisionState,
        conf.approval?.id || null,
        conf.approval?.version ?? null,
        conf.summary || "",
        conf.args || null,
        Boolean(state.isRunning),
        conf.approval?.id ? state.submittingApprovalIds.has(conf.approval.id) : false,
      ])
    : "";
  if (col.dataset.confirmSig !== confirmSig) {
    col.dataset.confirmSig = confirmSig;
    const existingCard = col.querySelector(":scope > .tool-confirm-card");
    if (!conf) {
      if (existingCard) existingCard.remove();
    } else {
      const nextCard = renderConfirmationCard(conf);
      if (existingCard) {
        col.replaceChild(nextCard, existingCard);
      } else {
        const beforeEl =
          col.querySelector(":scope > .chat-canvas-buttons") ||
          col.querySelector(":scope > .message-usage");
        if (beforeEl) {
          col.insertBefore(nextCard, beforeEl);
        } else {
          col.appendChild(nextCard);
        }
      }
    }
  }

  // Canvas jump buttons live outside the chat bubble (styled like .cover__buttons)
  const surfacesSig = item.surfaceRefs.map((s) => `${s.id}:${s.artifactUrl || ""}`).join("|");
  if (col.dataset.surfacesSig !== surfacesSig) {
    col.dataset.surfacesSig = surfacesSig;
    let btnGroup = col.querySelector(":scope > .chat-canvas-buttons");
    if (item.surfaceRefs.length === 0) {
      if (btnGroup) btnGroup.remove();
    } else {
      if (!btnGroup) {
        btnGroup = document.createElement("div");
        btnGroup.className = "chat-canvas-buttons";
        const standaloneUsage = col.querySelector(":scope > .message-usage");
        if (standaloneUsage) {
          col.insertBefore(btnGroup, standaloneUsage);
        } else {
          col.appendChild(btnGroup);
        }
      }
      btnGroup.replaceChildren();
      for (const surf of item.surfaceRefs) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "button button--protected canvas-jump-btn";

        const icon = document.createElement("span");
        icon.className = "google-symbols filled canvas-jump-icon";
        icon.setAttribute("aria-hidden", "true");
        icon.textContent = surf.icon || "spark";

        const label = document.createElement("span");
        label.className = "button__label canvas-jump-label";
        const strong = document.createElement("strong");
        strong.textContent = surf.title;
        label.appendChild(strong);

        const cta = document.createElement("span");
        cta.className = "canvas-jump-cta";
        cta.textContent = surf.cta || "View on Canvas →";

        btn.append(icon, label, cta);
        btn.addEventListener("click", () => {
          if (typeof surf.onOpen === "function") {
            surf.onOpen();
          } else {
            focusSurfaceOnCanvas(surf.id);
          }
        });
        btnGroup.appendChild(btn);

        if (surf.artifactUrl) {
          const openBtn = document.createElement("a");
          openBtn.className = "button button--protected canvas-jump-btn artifact-open-btn";
          openBtn.href = surf.artifactUrl;
          openBtn.target = "_blank";
          openBtn.rel = "noreferrer";
          openBtn.title = `Open ${surf.filename || surf.title} in new tab`;

          const openIcon = document.createElement("span");
          openIcon.className = "google-symbols canvas-jump-icon";
          openIcon.setAttribute("aria-hidden", "true");
          openIcon.textContent = "open_in_new";

          const openLabel = document.createElement("span");
          openLabel.className = "button__label canvas-jump-label";
          openLabel.textContent = surf.filename || "Open";

          openBtn.append(openIcon, openLabel);
          btnGroup.appendChild(openBtn);
        }
      }
    }
  }

  // Per-turn token telemetry & cost printed cleanly below the message/pills
  updateUsageFooter(col, { isUser: item.isUser, usage: item.usage });
};

const visibleItemMemo = new WeakMap();

export const renderTranscript = () => {
  updateSessionUsageUi();
  // Decide whether to follow the bottom *before* mutating the DOM: only
  // stick when the user is already near the bottom (or the session changed),
  // so scrolling up to read an earlier message is not fought by streaming.
  const sessionKey = state.activeSession?.id || "";
  const isNewSessionView = els.chatTranscript._renderedSessionId !== sessionKey;
  els.chatTranscript._renderedSessionId = sessionKey;
  const nearBottom =
    els.chatTranscript.scrollHeight - els.chatTranscript.scrollTop - els.chatTranscript.clientHeight < 40;
  const stickToBottom = prefs.autoScroll && (nearBottom || isNewSessionView);
  const visibleItems = [];
  // Everything a memoised item, or the row rendered from it, depends on
  // besides the event itself. The usage prefs and pricing are here because the
  // row is skipped when its item is unchanged, and the footer reads them.
  const surfaceStateStamp = [
    state.canvasSurfaces.map((s) => `${s.id}@${s.renderSig || ""}`).join("|"),
    overlayTriggersById.size,
    sessionArtifactNames.size,
    prefs.showTools ? 1 : 0,
    prefs.showMessageUsage ? 1 : 0,
    prefs.showCost ? 1 : 0,
    usageGeneration(),
    state.approvalsGeneration || 0,
    state.isRunning ? 1 : 0,
  ].join(":");
  const currentUserLabel = state.currentUser?.name || state.currentUser?.email || "You";
  const confirmationsByEventIdx = buildEventConfirmationMap(
    state.currentEvents,
    state.sessionApprovals
  );

  state.currentEvents.forEach((ev, idx) => {
    // Non-partial historical event objects are immutable across streaming frames;
    // reuse their projected item so streaming remains O(1) in session length.
    if (!ev?.partial && ev && typeof ev === "object") {
      const cached = visibleItemMemo.get(ev);
      if (
        cached &&
        cached.stamp === surfaceStateStamp &&
        cached.idx === idx &&
        cached.userLabel === currentUserLabel
      ) {
        if (cached.item) visibleItems.push(cached.item);
        return;
      }
    }

    const parts = ev?.content?.parts || [];
    const hasToolOrUi = parts.some(
      (p) =>
        p &&
        ("functionCall" in p ||
          "function_call" in p ||
          "functionResponse" in p ||
          "function_response" in p)
    );
    const isUser = !hasToolOrUi && isUserEvent(ev);

    const textContent = parts
      .map((p) => (typeof p?.text === "string" ? p.text : ""))
      .filter(Boolean)
      .join("");

    const toolParts = [];
    const surfaceRefs = [];

    parts.forEach((part, partIdx) => {
      if (!part || typeof part !== "object") return;
      const callName = extractToolCallName(part);
      if (isUiToolName(callName)) {
        return; // Skip raw `DrawToolset` / `render_*` functionCall pills in chat
      }
      const uiResp = extractUiResponse(part);
      if (uiResp) {
        const drawnHit = extractDrawnEnvelope(part);
        const surfaceId =
          eventPartSurfaces.get(`${idx}:${partIdx}`) ||
          drawnHit?.drawn?.surfaceId ||
          `surface-${ev.id || idx}-0`;
        const found =
          state.canvasSurfaces.find((s) => s.id === surfaceId) ||
          overlayTriggersById.get(surfaceId);
        if (found && !surfaceRefs.some((s) => s.id === found.id)) {
          surfaceRefs.push(found);
        }
        return;
      }
      if ("name" in part || "functionResponse" in part || "function_response" in part) {
        toolParts.push(part);
      }
    });

    const eventArtifacts = extractEventArtifacts(ev);
    eventArtifacts.forEach((_, artIdx) => {
      const surfaceId = `surface-artifact-${ev.id || idx}-${artIdx}`;
      const found = state.canvasSurfaces.find((s) => s.id === surfaceId);
      if (found) surfaceRefs.push(found);
    });

    const visibleTools = prefs.showTools ? toolParts : [];
    const confirmation = confirmationsByEventIdx.get(idx) || null;
    const renderedText =
      confirmation && isBoilerplateConfirmationText(textContent, confirmation.toolName)
        ? ""
        : textContent;

    if (!renderedText && visibleTools.length === 0 && surfaceRefs.length === 0 && !confirmation) {
      if (!ev?.partial && ev && typeof ev === "object") {
        visibleItemMemo.set(ev, {
          stamp: surfaceStateStamp,
          idx,
          userLabel: currentUserLabel,
          item: null,
        });
      }
      return;
    }

    const authorLabel = isUser
      ? currentUserLabel
      : ev.author === APP_NAME
        ? "AdSpace Agent"
        : ev.author || "Agent";

    const item = {
      isUser,
      authorLabel,
      partial: !!ev.partial,
      textContent: renderedText,
      visibleTools,
      surfaceRefs,
      confirmation,
      usage: isUser ? null : cachedEventUsage(ev),
    };
    if (!ev?.partial && ev && typeof ev === "object") {
      visibleItemMemo.set(ev, {
        stamp: surfaceStateStamp,
        idx,
        userLabel: currentUserLabel,
        item,
      });
    }
    visibleItems.push(item);
  });

  if (!visibleItems.length) {
    els.chatTranscript.replaceChildren();
    const empty = document.createElement("div");
    empty.className = "transcript-empty-placeholder";
    style(empty, {
      margin: "auto",
      textAlign: "center",
      color: "var(--text-muted)",
      padding: "32px 18px",
      fontSize: "12.5px",
    });
    empty.textContent =
      "Ask a question on the left or pick a starter card on the right to begin.";
    els.chatTranscript.appendChild(empty);
    return;
  }

  els.chatTranscript
    .querySelectorAll(":scope > .transcript-empty-placeholder")
    .forEach((el) => el.remove());

  // On a session switch, drop the old rows instead of reusing them so the
  // per-message counters do not animate from the previous session's values.
  if (isNewSessionView) els.chatTranscript.replaceChildren();

  const existingRows = Array.from(els.chatTranscript.querySelectorAll(":scope > .message-row"));

  visibleItems.forEach((item, idx) => {
    const roleKey = item.isUser ? "user" : "agent";
    let row = existingRows[idx];

    if (!row || row.dataset.roleKey !== roleKey || row.dataset.authorLabel !== item.authorLabel) {
      const newRow = document.createElement("div");
      newRow.className = `message-row ${item.isUser ? "message-row-user" : "message-row-agent"}`;
      newRow.dataset.roleKey = roleKey;
      newRow.dataset.authorLabel = item.authorLabel;

      const avatar = createAvatarElement(item.isUser, item.authorLabel);
      const col = document.createElement("div");
      col.className = "message-col";
      newRow.append(avatar, col);

      if (row) {
        els.chatTranscript.replaceChild(newRow, row);
      } else {
        els.chatTranscript.appendChild(newRow);
      }
      row = newRow;
    }

    if (row._renderedItem === item) return;
    row._renderedItem = item;
    const col = row.querySelector(":scope > .message-col");
    updateMessageCol(col, item);
  });

  while (els.chatTranscript.children.length > visibleItems.length) {
    els.chatTranscript.lastElementChild.remove();
  }

  if (stickToBottom) {
    els.chatTranscript.scrollTop = els.chatTranscript.scrollHeight;
  }
};

export const canvasTabIdFor = (surfaceId) => `canvas-tab-${surfaceId}`;
export const canvasPanelIdFor = (surfaceId) => `canvas-panel-${surfaceId}`;

export const renderCanvas = () => {
  // Rebuilding the tablist destroys the focused tab; remember whether focus
  // was inside so it can be restored on the newly active tab afterwards.
  const hadTabFocus = els.canvasTabs.contains(document.activeElement);
  els.canvasSurfacesEl.replaceChildren();
  els.canvasTabs.replaceChildren();

  if (state.canvasSurfaces.length === 0) {
    els.canvasEmpty.classList.remove("hidden");
    els.canvasTabs.classList.add("hidden");
    return;
  }

  if (prefs.canvasMode === "stacked") {
    state.activeSurfaceId = "all";
  } else if (
    state.activeSurfaceId === "all" ||
    !state.canvasSurfaces.some((s) => s.id === state.activeSurfaceId)
  ) {
    state.activeSurfaceId = state.canvasSurfaces[state.canvasSurfaces.length - 1].id;
  }

  els.canvasEmpty.classList.add("hidden");
  els.canvasTabs.classList.remove("hidden");

  const makeTab = (id, label, isActive, controlsId) => {
    const tab = document.createElement("button");
    tab.type = "button";
    tab.id = canvasTabIdFor(id);
    tab.className = `canvas-tab ${isActive ? "active" : ""}`;
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-selected", String(isActive));
    tab.setAttribute("aria-controls", controlsId);
    // Roving tabindex: only the selected tab is in the Tab order.
    tab.tabIndex = isActive ? 0 : -1;
    tab.textContent = label;
    return tab;
  };

  const allActive = prefs.canvasMode === "stacked";
  const allBtn = makeTab(
    "all",
    `All Cards (${state.canvasSurfaces.length})`,
    allActive,
    els.canvasSurfacesEl.id || "canvas-surfaces"
  );
  allBtn.addEventListener("click", () => {
    state.activeSurfaceId = "all";
    prefs.canvasMode = "stacked";
    applyPreferences({ rerender: false });
    renderCanvas();
  });
  els.canvasTabs.appendChild(allBtn);

  state.canvasSurfaces.forEach((surf) => {
    const isActive = prefs.canvasMode === "focused" && state.activeSurfaceId === surf.id;
    const tab = makeTab(surf.id, surf.title, isActive, canvasPanelIdFor(surf.id));
    tab.addEventListener("click", () => {
      focusSurfaceOnCanvas(surf.id);
    });
    els.canvasTabs.appendChild(tab);
  });

  const visibleSurfaces =
    prefs.canvasMode === "focused" && state.activeSurfaceId !== "all"
      ? state.canvasSurfaces.filter((s) => s.id === state.activeSurfaceId)
      : state.canvasSurfaces;

  for (const surf of visibleSurfaces) {
    const group = document.createElement("div");
    group.setAttribute("data-surface-id", surf.id);
    group.id = canvasPanelIdFor(surf.id);
    group.setAttribute("role", "tabpanel");
    group.setAttribute("aria-labelledby", canvasTabIdFor(allActive ? "all" : surf.id));
    style(group, { display: "flex", flexDirection: "column", gap: "14px" });
    for (const card of surf.cards) {
      group.appendChild(card);
    }
    els.canvasSurfacesEl.appendChild(group);
  }

  if (hadTabFocus) {
    const selected = els.canvasTabs.querySelector('[role="tab"][aria-selected="true"]');
    if (selected) selected.focus();
  }
};

// Arrow / Home / End move between canvas tabs and activate the target
// (activation re-renders, which re-focuses the selected tab above).
els.canvasTabs.addEventListener("keydown", (e) => {
  const tabs = Array.from(els.canvasTabs.querySelectorAll('[role="tab"]'));
  if (!tabs.length) return;
  const idx = tabs.indexOf(document.activeElement);
  let next;
  if (e.key === "ArrowRight") next = idx < 0 ? 0 : (idx + 1) % tabs.length;
  else if (e.key === "ArrowLeft") next = idx < 0 ? tabs.length - 1 : (idx - 1 + tabs.length) % tabs.length;
  else if (e.key === "Home") next = 0;
  else if (e.key === "End") next = tabs.length - 1;
  else return;
  e.preventDefault();
  tabs[next].focus();
  tabs[next].click();
});

els.exportUiBtn.addEventListener("click", () => {
  if (!state.canvasSurfaces.length) return;
  const payload = state.canvasSurfaces.map((s) => s.raw);
  const blob = new Blob([JSON.stringify(payload, null, 2)], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = `adspace-ui-${state.activeSession?.id?.slice(0, 8) || "canvas"}.json`;
  a.click();
  // Revoke after the click has been dispatched; revoking synchronously can
  // cancel the download in some browsers.
  setTimeout(() => URL.revokeObjectURL(url), 0);
});

els.clearUiBtn.addEventListener("click", () => {
  state.canvasSurfaces = [];
  renderCanvas();
});
