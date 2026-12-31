/** Friends management page with Online/All/Pending/Blocked/Add tabs and search. */

import { useState, useEffect, useMemo,useRef } from "react";
import { useTranslation } from "react-i18next";
import {useAuthStore} from "../../stores/authStore";
import {getAuthGeneration} from "../../api/client";
import { useFriendStore } from "../../stores/friendStore";
import { useBlockStore } from "../../stores/blockStore";
import { useDMStore } from "../../stores/dmStore";
import { useUIStore } from "../../stores/uiStore";
import { useConfirmStore } from "../../stores/confirmStore";
import { useP2PCallStore } from "../../stores/p2pCallStore";
import { useToastStore } from "../../stores/toastStore";
import FriendItem from "./FriendItem";
import FriendRequestForm from "./FriendRequestForm";
import BlockedList from "./BlockedList";
import PersonalizedSuggestions from "./PersonalizedSuggestions";
import type { FriendshipWithUser } from "../../types";

const EMPTY_FRIENDS: FriendshipWithUser[] = [];

type FriendsTab = "online" | "all" | "pending" | "blocked" | "add";

function FriendsView() {
  const { t } = useTranslation("common");
  const [activeTab, setActiveTab] = useState<FriendsTab>("online");
  const [searchQuery, setSearchQuery] = useState("");

  const owner=useAuthStore(s=>s.user?.id),generation=useAuthStore(()=>getAuthGeneration());
  const cachedFriends=useFriendStore(s=>s.friends),cachedIncoming=useFriendStore(s=>s.incoming),cachedOutgoing=useFriendStore(s=>s.outgoing);
  const friendOwner=useFriendStore(s=>s.ownerId),friendGeneration=useFriendStore(s=>s.authGeneration),friendsStatus=useFriendStore(s=>s.friendsStatus);
  const ownSnapshot=!!owner&&friendOwner===owner&&friendGeneration===generation;
  const friends=ownSnapshot?cachedFriends:EMPTY_FRIENDS,incoming=ownSnapshot?cachedIncoming:EMPTY_FRIENDS,outgoing=ownSnapshot?cachedOutgoing:EMPTY_FRIENDS;
  const retryPending=useRef(false);

  const fetchFriends = useFriendStore((s) => s.fetchFriends);
  const fetchRequests = useFriendStore((s) => s.fetchRequests);
  const acceptRequest = useFriendStore((s) => s.acceptRequest);
  const declineRequest = useFriendStore((s) => s.declineRequest);
  const removeFriend = useFriendStore((s) => s.removeFriend);
  const blockedCount = useBlockStore((s) => s.blockedUserIds.length);

  const createOrGetChannel = useDMStore((s) => s.createOrGetChannel);
  const selectDM = useDMStore((s) => s.selectDM);
  const fetchMessages = useDMStore((s) => s.fetchMessages);
  const openTab = useUIStore((s) => s.openTab);
  const confirmOpen = useConfirmStore((s) => s.open);
  const initiateCall = useP2PCallStore((s) => s.initiateCall);
  const addToast = useToastStore((s) => s.addToast);

  // Fetch on mount
  useEffect(() => {
    fetchFriends();
    fetchRequests();
  }, [fetchFriends, fetchRequests]);

  // Filter non-offline friends
  const onlineFriends = friends.filter(
    (f) => f.user_status !== "offline"
  );

  // Search filter (case-insensitive on display_name / username)
  const query = searchQuery.trim().toLowerCase();

  const filteredOnline = useMemo(
    () =>
      query
        ? onlineFriends.filter(
            (f) =>
              (f.display_name ?? "").toLowerCase().includes(query) ||
              f.username.toLowerCase().includes(query)
          )
        : onlineFriends,
    [onlineFriends, query]
  );

  const filteredAll = useMemo(
    () =>
      query
        ? friends.filter(
            (f) =>
              (f.display_name ?? "").toLowerCase().includes(query) ||
              f.username.toLowerCase().includes(query)
          )
        : friends,
    [friends, query]
  );

  /** Open or create DM channel and navigate to it */
  async function handleSendMessage(userId: string, displayName: string) {
    const channelId = await createOrGetChannel(userId);
    if (channelId) {
      selectDM(channelId);
      openTab(channelId, "dm", displayName);
      fetchMessages(channelId);
    } else {
      // createOrGetChannel returns null on API failure (rate-limit, blocked
      // user, DM privacy denial, network error). Previously this exited
      // silently — the click button simply did nothing, which the user
      // reads as "the chat icon is broken". Surface the failure as a toast
      // so they know to try again or check their connection.
      addToast("error", t("dmOpenFailed"));
    }
  }

  /** Remove friend with confirmation dialog */
  async function handleRemoveFriend(friendship: FriendshipWithUser) {
    const name = friendship.display_name ?? friendship.username;
    const ok = await confirmOpen({
      title: t("friendRemove"),
      message: t("friendRemoveConfirm", { username: name }),
      confirmLabel: t("friendRemove"),
      danger: true,
    });
    if (ok) removeFriend(friendship.user_id);
  }

  /** Reset search when switching tabs */
  function handleTabChange(tab: FriendsTab) {
    setActiveTab(tab);
    setSearchQuery("");
  }

  function renderList(list: FriendshipWithUser[], type: "friend" | "incoming" | "outgoing") {
    if (list.length === 0) {
      return (
        <div className="fv-empty" role="status">
          <p>{query
            ? t("noResults")
            : type === "friend"
              ? t(activeTab === "online" && friends.length > 0 ? "noOnlineFriends" : "noFriendsYet")
              : type === "incoming"
                ? t("noIncomingRequests")
                : t("noOutgoingRequests")}</p>
          {query ? (
            <button className="ch-tree-empty-action" onClick={() => setSearchQuery("")}>{t("clear")}</button>
          ) : type === "friend" && (
            <>
              <p>{t(friends.length > 0 ? "offlineFriendsHint" : "noFriendsHint")}</p>
              <button className="ch-tree-empty-action" onClick={() => handleTabChange(friends.length > 0 ? "all" : "add")}>
                {t(friends.length > 0 ? "friendsAll" : "addFriend")}
              </button>
            </>
          )}
        </div>
      );
    }

    return (
      <div className="fv-list">
        {list.map((item) => (
          <FriendItem
            key={item.id}
            friendship={item}
            type={type}
            onAccept={type === "incoming" ? () => acceptRequest(item.id) : undefined}
            onDecline={type === "incoming" || type === "outgoing" ? () => declineRequest(item.id) : undefined}
            onRemove={type === "friend" ? () => handleRemoveFriend(item) : undefined}
            onSendMessage={
              type === "friend"
                ? () => handleSendMessage(item.user_id, item.display_name ?? item.username)
                : undefined
            }
            onVoiceCall={type === "friend" ? () => initiateCall(item.user_id, "voice") : undefined}
            onVideoCall={type === "friend" ? () => initiateCall(item.user_id, "video") : undefined}
          />
        ))}
      </div>
    );
  }

  function renderFriends(list:FriendshipWithUser[]){
    const status=ownSnapshot?friendsStatus:"idle";
    const retry=async()=>{if(retryPending.current)return;retryPending.current=true;try{await fetchFriends();}finally{retryPending.current=false;}};
    return <>{status==="error"?<div role="alert"><p>{t("somethingWentWrong")}</p><button type="button" onClick={()=>void retry()}>{t("errorBoundary.retry")}</button></div>:status!=="ready"?<p role="status">{t("loading")}</p>:null}
      {list.length>0||status==="ready"?renderList(list,"friend"):null}</>;
  }

  /** Search bar shown only on Online and All tabs */
  const showSearch = activeTab === "online" || activeTab === "all";

  return (
    <div className="friends-view">
      <PersonalizedSuggestions />
      {/* Header */}
      <div className="fv-header">
        <h2 className="fv-title">{t("friends")}</h2>
        <div className="fv-tabs">
          <button
            className={`fv-tab${activeTab === "online" ? " active" : ""}`}
            onClick={() => handleTabChange("online")}
          >
            {t("friendsOnline")}
            {onlineFriends.length > 0 && (
              <span className="fv-tab-count">{onlineFriends.length}</span>
            )}
          </button>
          <button
            className={`fv-tab${activeTab === "all" ? " active" : ""}`}
            onClick={() => handleTabChange("all")}
          >
            {t("friendsAll")}
            {friends.length > 0 && (
              <span className="fv-tab-count">{friends.length}</span>
            )}
          </button>
          <button
            className={`fv-tab${activeTab === "pending" ? " active" : ""}`}
            onClick={() => handleTabChange("pending")}
          >
            {t("friendsPending")}
            {(incoming.length + outgoing.length) > 0 && (
              <span className="fv-tab-count">{incoming.length + outgoing.length}</span>
            )}
          </button>
          <button
            className={`fv-tab${activeTab === "blocked" ? " active" : ""}`}
            onClick={() => handleTabChange("blocked")}
          >
            {t("friendsBlocked")}
            {blockedCount > 0 && (
              <span className="fv-tab-count">{blockedCount}</span>
            )}
          </button>
          <button
            className={`fv-tab fv-tab-add${activeTab === "add" ? " active" : ""}`}
            onClick={() => handleTabChange("add")}
          >
            {t("addFriend")}
          </button>
        </div>
      </div>

      {/* Content area */}
      <div className="fv-content">
        {/* Search */}
        {showSearch && (
          <div className="fv-search">
            <input
              className="fv-search-input"
              type="text"
              placeholder={t("friendSearchPlaceholder")}
              aria-label={t("friendSearchPlaceholder")}
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
          </div>
        )}

        {activeTab === "online" ? (
          renderFriends(filteredOnline)
        ) : activeTab === "all" ? (
          renderFriends(filteredAll)
        ) : activeTab === "pending" ? (
          <div>
            {incoming.length > 0 && (
              <div className="fv-pending-section">
                <h3 className="fv-pending-title">{t("friendsIncoming")} — {incoming.length}</h3>
                {renderList(incoming, "incoming")}
              </div>
            )}
            {outgoing.length > 0 && (
              <div className="fv-pending-section">
                <h3 className="fv-pending-title">{t("friendsOutgoing")} — {outgoing.length}</h3>
                {renderList(outgoing, "outgoing")}
              </div>
            )}
            {incoming.length === 0 && outgoing.length === 0 && (
              <div className="fv-empty">{t("noPendingRequests")}</div>
            )}
          </div>
        ) : activeTab === "blocked" ? (
          <BlockedList searchQuery={searchQuery} />
        ) : (
          <FriendRequestForm />
        )}
      </div>
    </div>
  );
}

export default FriendsView;
