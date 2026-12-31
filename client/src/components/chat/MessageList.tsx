import { highlightMessage } from "../../utils/highlightMessage";
/** MessageList — Scrollable message container with auto-scroll, infinite scroll, and compact mode. */

import { useEffect, useLayoutEffect, useRef, useCallback, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useChatContext } from "../../hooks/useChatContext";
import { useConversationPageShortcut } from "../../hooks/useConversationPageShortcut";
import { useNewestBeingRead } from "../../hooks/useNewestBeingRead";
import { useWindowFocused } from "../../hooks/useWindowFocused";
import { useAuthStore } from "../../stores/authStore";
import { composerKey, conversationScrollPositions as scrollPositions } from "../../stores/composerDraftStore";
import { useActiveMembers } from "../../stores/memberStore";
import { useReadStateStore } from "../../stores/readStateStore";
import { MessageSkeleton } from "../shared/Skeleton";
import Message from "./Message";
import JumpToPresentPill from "./JumpToPresentPill";
import { SERVER_APPLICATIONS_CHANGED_EVENT, listServerApplicationActions, type ApplicationAction } from "../../api/applications";

/** Compact threshold for consecutive messages from same author (ms) */
const COMPACT_THRESHOLD = 5 * 60 * 1000;

function MessageList() {
  const { t } = useTranslation("chat");
  const {
    mode,
    serverId,
    channelId,
    channelName,
    messages,
    isLoading,
    isLoadingMore,
    hasMore,
    hasMoreAfter,
    fetchMessages,
    fetchOlderMessages,
    fetchNewerMessages,
    jumpToPresent,
    scrollToMessageId,
    setScrollToMessageId,
    editMessage,
    deleteMessage,
    toggleReaction,
    setReplyingTo,
    pinMessage,
    unpinMessage,
    isMessagePinned,
    canManageMessages,
    showRoleColors,
    members: ctxMembers,
  } = useChatContext();
  const [applicationActions, setApplicationActions] = useState<ApplicationAction[]>([]);
  useEffect(() => {
    let current = true;
    if (mode !== "channel" || !serverId) { setApplicationActions([]); return () => { current = false; }; }
    const refresh = () => void listServerApplicationActions(serverId, () => current).then(result => {
      if (current) setApplicationActions(result.success ? (result.data?.actions ?? []) : []);
    }).catch(() => { if (current) setApplicationActions([]); });
    const onApplicationsChanged = (event: Event) => {
      const changedServerID = (event as CustomEvent<{ serverID?: string }>).detail?.serverID;
      if (!changedServerID || changedServerID === serverId) refresh();
    };
    refresh();
    window.addEventListener(SERVER_APPLICATIONS_CHANGED_EVENT, onApplicationsChanged);
    return () => {
      current = false;
      window.removeEventListener(SERVER_APPLICATIONS_CHANGED_EVENT, onApplicationsChanged);
    };
  }, [mode, serverId]);

  const [atBottom, setAtBottom] = useState(true);
  const focused = useWindowFocused();
  useNewestBeingRead(mode === "channel" ? channelId : undefined, focused && atBottom && !isLoading && !hasMoreAfter);

  const currentUser = useAuthStore((s) => s.user);
  const scrollKey = composerKey(currentUser?.id, mode, channelId, serverId);
  const members = useActiveMembers();

  // Per-row props for the memoized Message rows. This component re-renders
  // on every context change anyway; the rows only re-render when their own
  // props change (see Message.tsx for the memo rationale).
  const memberById = useMemo(
    () => new Map(ctxMembers.map((m) => [m.id, m])),
    [ctxMembers],
  );
  const currentMember = currentUser ? memberById.get(currentUser.id) : undefined;

  const scrollRef = useRef<HTMLDivElement>(null);
  const keyboardReply = useRef<{ targetId: string; button: HTMLElement; conversation: string } | null>(null);
  useConversationPageShortcut(
    mode === "dm" ? { kind: "dm", id: channelId } : { kind: "channel", id: channelId, serverId },
    scrollRef,
  );
  const contentRef = useRef<HTMLDivElement>(null);
  /**
   * "Should we stay pinned to the bottom?" — intent flag updated by user
   * scrolling. Replaces the older `stickToBottomRef` which mixed "current
   * position" with "user's intent" and missed the case where async
   * content (images, embeds, GIFs) expanded after we'd already scrolled
   * to bottom, pushing the last message out of view without us catching
   * up via a ResizeObserver.
   */
  const stickToBottomRef = useRef(true);
  /** Last observed scrollTop — used to detect direction in handleScroll. */
  const prevScrollTopRef = useRef(0);
  const prevMessageCountRef = useRef(0);
  /** Tracks the channelId we've already restored scroll for, so the
   *  layout-effect below stays a one-shot per channel even though
   *  messages.length is now in its dep array (lint required it because
   *  the body reads messages.length). */
  const restoredForChannelRef = useRef<string | null>(null);
  /** Mirror of hasMoreAfter for the ResizeObserver callbacks (created once). */
  const hasMoreAfterRef = useRef(false);

  // A jumped-to window is anchored to the target message, not the floor:
  // while newer messages exist after it, nothing may snap to the bottom.
  // Back at the present (pill, own send, or forward paging hit the tail):
  // re-arm the one-shot restore so the list lands on the bottom like a fresh open.
  useEffect(() => {
    const wasDetached = hasMoreAfterRef.current;
    hasMoreAfterRef.current = hasMoreAfter;
    if (hasMoreAfter) {
      stickToBottomRef.current = false;
    } else if (wasDetached) {
      restoredForChannelRef.current = null;
      scrollPositions.delete(scrollKey);
    }
  }, [hasMoreAfter, scrollKey]);

  /**
   * Virtualized rows — only the visible window (+overscan) mounts to the DOM.
   * Channels with 1000+ messages previously rendered every row (plus
   * reactions/embeds), which made channel switches and scrolling crawl.
   * measureElement handles dynamic heights (embeds/images/reactions expand
   * asynchronously); getItemKey keeps measurements stable across prepends.
   */
  const virtualizer = useVirtualizer({
    count: messages.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 56,
    overscan: 12,
    getItemKey: (index) => messages[index].id,
  });

  // ─── Mention Navigation State ───
  const seenMentions = useReadStateStore((s) => s.seenMentions[channelId]);
  const markMentionSeen = useReadStateStore((s) => s.markMentionSeen);

  // Compute unseen mention message IDs (exclude already-seen mentions)
  const mentionMessageIds = useMemo(() => {
    if (!currentUser) return [];
    const myMember = members.find((m) => m.id === currentUser.id);
    const myRoleIds = myMember?.roles?.length
      ? new Set(myMember.roles.map((r) => r.id))
      : null;

    const ids: string[] = [];
    for (const msg of messages) {
      // Skip mentions already seen by the user
      if (seenMentions?.has(msg.id)) continue;

      if (msg.mentions?.includes(currentUser.id)) {
        ids.push(msg.id);
        continue;
      }
      if (msg.role_mentions?.length && myRoleIds) {
        if (msg.role_mentions.some((rid) => myRoleIds.has(rid))) {
          ids.push(msg.id);
        }
      }
    }
    return ids;
  }, [messages, currentUser, members, seenMentions]);

  const mentionCount = mentionMessageIds.length;

  function handleMentionNavClick() {
    if (mentionCount === 0) return;
    const msgId = mentionMessageIds[0];

    // Mark as seen — removes from the list permanently (survives channel switch)
    markMentionSeen(channelId, msgId);

    setScrollToMessageId(msgId);
  }

  // Fetch messages on channel change, disable auto-scroll during transition
  useEffect(() => {
    stickToBottomRef.current = false;
    // Allow the restore-effect below to run again for the new channel.
    restoredForChannelRef.current = null;

    if (channelId) {
      void fetchMessages();
    }
  }, [channelId, fetchMessages, scrollKey]);

  // scrollToBottom lifted up (declaration moved here from below) so
  // the auto-scroll useEffect can call it without
  // react-hooks/immutability flagging a forward reference. Pure DOM
  // mutation, no state, no captured render values — useCallback
  // wrapping would be ceremony.
  function scrollToBottom() {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }

  // Auto-scroll on new message (only when already at bottom, and never
  // while a jumped-to window is appending forward pages)
  useEffect(() => {
    if (
      messages.length > prevMessageCountRef.current &&
      stickToBottomRef.current &&
      !hasMoreAfterRef.current
    ) {
      scrollToBottom();
    }
    prevMessageCountRef.current = messages.length;
  }, [messages.length]);

  // Pin-to-bottom on async content load. Without this, images / embeds /
  // GIFs that resolve AFTER initial render grow the message list height
  // and push the latest message off-screen — even though we WERE at the
  // bottom when the message arrived. ResizeObserver fires on every
  // content size change; if the user hasn't scrolled away, re-snap to
  // the bottom.
  //
  // Using stickToBottomRef as the trigger (intent) instead of measuring
  // current position avoids a feedback loop where the auto-scroll
  // changes scrollTop and the observer re-fires.
  useEffect(() => {
    const content = contentRef.current;
    if (!content) return;
    const observer = new ResizeObserver(() => {
      if (stickToBottomRef.current && !hasMoreAfterRef.current && scrollRef.current) {
        scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
      }
    });
    observer.observe(content);
    return () => observer.disconnect();
  }, []);

  // Re-pin when the SCROLL VIEWPORT shrinks (as opposed to the content growing
  // — that's the observer above). The Android soft keyboard opens by lifting
  // the app-shell height (see .mqvi-app.mobile in globals.css); scrollRef's
  // clientHeight drops while its content stays put, and without this hook the
  // newest message and the composer end up hidden behind the keyboard.
  // We only re-pin on SHRINK — growth (keyboard closes) shouldn't yank a
  // user who scrolled up back down.
  useEffect(() => {
    const viewport = scrollRef.current;
    if (!viewport) return;
    let prevHeight = viewport.clientHeight;
    const observer = new ResizeObserver(() => {
      const h = viewport.clientHeight;
      if (h < prevHeight && stickToBottomRef.current) {
        viewport.scrollTop = viewport.scrollHeight;
      }
      prevHeight = h;
    });
    observer.observe(viewport);
    return () => observer.disconnect();
  }, []);

  /**
   * Restore scroll position — runs before paint via useLayoutEffect.
   *
   * One-shot per channel: guarded by restoredForChannelRef so new
   * messages arriving in the same channel don't re-trigger the body
   * (which would jump the scrollbar away from the user's position).
   * The guard is reset to null when channelId changes (see fetch
   * useEffect above), allowing the next channel's restore to run.
   */
  useLayoutEffect(() => {
    if (restoredForChannelRef.current === scrollKey) return;
    if (isLoading || messages.length === 0 || !scrollRef.current) return;

    restoredForChannelRef.current = scrollKey;

    const savedPos = scrollPositions.get(scrollKey);
    if (savedPos !== undefined) {
      scrollRef.current.scrollTop = savedPos;
      // Stick-to-bottom intent matches whatever position we restored to:
      // if the user was within ~20px of the floor when they left this
      // channel, keep them pinned as new messages arrive.
      const { scrollTop, scrollHeight, clientHeight } = scrollRef.current;
      stickToBottomRef.current = scrollHeight - scrollTop - clientHeight < 20;
      prevScrollTopRef.current = scrollTop;
    } else {
      scrollToBottom();
      // No saved position → user just opened the channel → keep them pinned.
      stickToBottomRef.current = true;
      prevScrollTopRef.current = scrollRef.current.scrollTop;
    }
    prevMessageCountRef.current = messages.length;
    setAtBottom(stickToBottomRef.current);
  }, [isLoading, channelId, messages.length, scrollKey]);

  /** Scroll-to-message effect — shared by reply previews and mention navigation.
   *  Index-based: with virtualization the target row may not be in the DOM
   *  until scrollToIndex brings it into the window, so the highlight is
   *  applied one frame later. */
  useEffect(() => {
    if (!scrollToMessageId) return;

    const targetId = scrollToMessageId;
    const idx = messages.findIndex((m) => m.id === targetId);
    if (idx < 0) {
      setScrollToMessageId(null);
      return;
    }

    virtualizer.scrollToIndex(idx, { align: "center" });
    const raf = requestAnimationFrame(() => {
      const el = scrollRef.current?.querySelector<HTMLElement>(`#${CSS.escape(`msg-${targetId}`)}`);
      if (el) {
        const jump = keyboardReply.current;
        if (jump?.targetId === targetId && jump.conversation === scrollKey &&
            (document.activeElement === jump.button || document.activeElement === document.body)) {
          el.focus({ preventScroll: true });
        }
        keyboardReply.current = null;
        highlightMessage(el);
      }
      // Clearing the request reruns this effect and cancels its pending frame.
      setScrollToMessageId(null);
    });
    return () => cancelAnimationFrame(raf);
  }, [scrollToMessageId, setScrollToMessageId, messages, virtualizer, scrollKey]);

  /** Scroll handler — save position + update stick-to-bottom intent + trigger infinite scroll */
  const handleScroll = useCallback(() => {
    if (!scrollRef.current) return;

    const { scrollTop, scrollHeight, clientHeight } = scrollRef.current;
    const prev = prevScrollTopRef.current;

    // Direction-aware sticky update. The old `< 20px from bottom` check
    // was correct for the FALLING edge (user-scrolled-up-from-bottom)
    // but flipped sticky=true back on every programmatic scroll-to-
    // bottom, which fought the ResizeObserver. Now: a user-initiated
    // scroll UP by 5+ pixels turns sticky OFF, returning to within
    // 20px of the floor turns it back ON.
    const distanceToBottom = scrollHeight - scrollTop - clientHeight;
    const nearBottom = distanceToBottom < 20;
    if (scrollTop < prev - 5) {
      stickToBottomRef.current = false;
    } else if (nearBottom && !hasMoreAfter) {
      stickToBottomRef.current = true;
    }
    prevScrollTopRef.current = scrollTop;
    setAtBottom(nearBottom || stickToBottomRef.current);

    if (channelId) {
      scrollPositions.set(scrollKey, scrollTop);
    }

    if (scrollTop < 100 && hasMore && !isLoadingMore && channelId) {
      const prevScrollHeight = scrollRef.current.scrollHeight;
      void fetchOlderMessages().then(() => {
        if (scrollRef.current) {
          scrollRef.current.scrollTop =
            scrollRef.current.scrollHeight - prevScrollHeight;
        }
      });
    }

    // Forward paging out of a jumped-to window. The store ignores
    // overlapping calls, so firing on every near-bottom scroll is safe.
    if (distanceToBottom < 100 && hasMoreAfter && channelId) {
      void fetchNewerMessages();
    }
  }, [hasMore, hasMoreAfter, isLoadingMore, channelId, scrollKey, fetchOlderMessages, fetchNewerMessages]);


  /** Compact mode for consecutive messages from same author within 5min. Replies always show full header. */
  function isCompact(index: number): boolean {
    if (index === 0) return false;

    const current = messages[index];
    if (current.reply_to_id) return false;

    const previous = messages[index - 1];

    if (current.user_id !== previous.user_id) return false;
    // Registration does not retroactively label older messages from this bot.
    if ((current.application_id ?? null) !== (previous.application_id ?? null)) return false;

    const timeDiff =
      new Date(current.created_at).getTime() -
      new Date(previous.created_at).getTime();

    return timeDiff < COMPACT_THRESHOLD;
  }

  if (!channelId) {
    return <div className="no-channel">{t("selectChannel")}</div>;
  }

  if (isLoading) {
    return (
      <div className="messages-scroll">
        <MessageSkeleton count={6} />
      </div>
    );
  }

  // Welcome icon: "#" for channels, "@" for DMs
  const welcomeIcon = mode === "dm" ? "@" : "#";

  return (
    <div style={{ position: "relative", flex: 1, minHeight: 0, display: "flex", flexDirection: "column", overflow: "hidden" }}>
      <div
        ref={scrollRef}
        onClickCapture={event => {
          const button = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-reply-target]") : null;
          const targetId = button?.dataset.replyTarget;
          keyboardReply.current = event.detail === 0 && button && targetId
            ? { targetId, button, conversation: scrollKey }
            : null;
        }}
        onScroll={handleScroll}
        className="messages-scroll"
      >
        {/* Inner content wrapper observed by ResizeObserver — fires when
            async media (images / embeds / GIFs) expand the message list
            after initial render so we can re-pin to the bottom. */}
        <div ref={contentRef}>
        {/* Loading more indicator */}
        {isLoadingMore && (
          <div style={{ display: "flex", justifyContent: "center", padding: "16px 0" }}>
            <div className="spinner" />
          </div>
        )}

        {/* Messages */}
        {messages.length === 0 ? (
          <div className="msg-welcome">
            <div className="msg-welcome-icon">
              <span>{welcomeIcon}</span>
            </div>
            <h2>
              {mode === "dm"
                ? t("welcomeDM", { user: channelName })
                : t("welcomeChannel", { channel: channelName })}
            </h2>
            <p>
              {mode === "dm"
                ? t("dmStart", { user: channelName })
                : t("channelStart", { channel: channelName })}
            </p>
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", justifyContent: "flex-end", padding: "8px 0" }}>
            {/* Spacer sized to the full (estimated+measured) list height;
                rows are absolutely positioned inside and translate to their
                virtual offsets. */}
            <div style={{ height: virtualizer.getTotalSize(), width: "100%", position: "relative" }}>
              {virtualizer.getVirtualItems().map((vi) => {
                const msg = messages[vi.index];
                return (
                  <div
                    key={`${scrollKey}:${String(vi.key)}`}
                    id={`msg-${msg.id}`}
                    tabIndex={-1}
                    data-index={vi.index}
                    ref={virtualizer.measureElement}
                    style={{
                      position: "absolute",
                      top: 0,
                      left: 0,
                      width: "100%",
                      transform: `translateY(${vi.start}px)`,
                    }}
                  >
                    <Message
                      message={msg}
                      isCompact={isCompact(vi.index)}
                      isPinned={isMessagePinned(msg.id)}
                      mode={mode}
                      cosmeticScope={mode === "channel" ? (serverId ?? null) : null}
                      canManageMessages={canManageMessages}
                      member={showRoleColors ? memberById.get(msg.user_id) : undefined}
                      currentMember={currentMember}
                      members={ctxMembers}
                      editMessage={editMessage}
                      deleteMessage={deleteMessage}
                      toggleReaction={toggleReaction}
                      setReplyingTo={setReplyingTo}
                      setScrollToMessageId={setScrollToMessageId}
                      pinMessage={pinMessage}
                      unpinMessage={unpinMessage}
                      channelId={channelId}
                      applicationActions={applicationActions}
                    />
                  </div>
                );
              })}
            </div>
          </div>
        )}
        </div>
      </div>

      {/* Jumped-to window with newer messages after it */}
      {hasMoreAfter && <JumpToPresentPill onClick={jumpToPresent} />}

      {/* Mention Navigation FAB */}
      {mentionCount > 0 && (
        <button
          className="mention-nav-fab"
          onClick={handleMentionNavClick}
          title={t("jumpToMention")}
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.5" strokeLinecap="round" strokeLinejoin="round">
            <circle cx="12" cy="12" r="4" />
            <path d="M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8" />
          </svg>
          <span>{mentionCount}</span>
        </button>
      )}
    </div>
  );
}

export default MessageList;
