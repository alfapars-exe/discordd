import { sortDMBySource, newerDMSource, preserveDMSourceSequence } from "../../utils/dmSourceOrder";
import type { StateCreator } from "zustand";
import type { DMChannelWithUser, DMMessage, ReactionGroup } from "../../types";
import { useUIStore } from "../uiStore";
import {
  createTypingHandler,
  updateMessageInRecord,
  deleteMessageFromRecord,
  updateReactionInRecord,
  updateAuthorInRecord,
} from "../shared/messageUtils";
import { sortChannelsByActivity } from "../shared/dmSort";
import type { DMStore } from "../dmStore";

/**
 * Live DM messages that arrived while their channel showed a jumped-to
 * window (hasMoreAfter). Lives here because the WS handler fills it; dmStore
 * drains it when forward paging reaches the tail and drops it on
 * jumpToPresent (the refetch covers those messages).
 */
const detachedDMMessages = new Map<string, DMMessage[]>();

type DMMetadataPatch = Partial<Pick<DMMessage,"reactions"|"is_pinned">>;
type HistoryBuffer = {readers:Set<symbol>; messages:Map<string,DMMessage>; metadata:Map<string,DMMetadataPatch>};
const historyBuffers = new Map<string,HistoryBuffer>();

/** Hold completed live events only while a history window is being loaded.
 * Multiple overlapping readers share events but release only their own lease. */
export function beginDMHistoryBuffer(channelId:string) {
  const buffer=historyBuffers.get(channelId)??{readers:new Set<symbol>(),messages:new Map<string,DMMessage>(),metadata:new Map<string,DMMetadataPatch>()};
  const reader=Symbol();buffer.readers.add(reader);historyBuffers.set(channelId,buffer);
  return {
    read:()=>historyBuffers.get(channelId)===buffer?[...buffer.messages.values()]:[],
    apply:(message:DMMessage):DMMessage=>historyBuffers.get(channelId)===buffer&&message.dm_channel_id===channelId
      ? {...message,...buffer.metadata.get(message.id)} : message,
    release:()=>{
      buffer.readers.delete(reader);
      if (!buffer.readers.size && historyBuffers.get(channelId)===buffer) historyBuffers.delete(channelId);
    },
  };
}

export function bufferDMHistoryEvent(message:DMMessage) {
  const buffer=historyBuffers.get(message.dm_channel_id);
  if (buffer) {
    const updated = preserveDMSourceSequence(buffer.messages.get(message.id), message);
    buffer.messages.set(message.id, { ...updated, ...buffer.metadata.get(message.id) });
  }
}

function bufferDMMetadata(channelId:string,messageId:string,patch:DMMetadataPatch) {
  const buffer=historyBuffers.get(channelId);
  if(buffer){
    buffer.metadata.set(messageId,{...buffer.metadata.get(messageId),...patch});
    const message=buffer.messages.get(messageId);
    if(message)buffer.messages.set(messageId,{...message,...patch});
  }
  const held=detachedDMMessages.get(channelId);
  if(held)detachedDMMessages.set(channelId,held.map(message=>message.id===messageId?{...message,...patch}:message));
}

/** Remove and return the held messages for a channel. */
export function takeDetachedDMMessages(channelId: string): DMMessage[] {
  const held = detachedDMMessages.get(channelId) ?? [];
  detachedDMMessages.delete(channelId);
  return held;
}

/** Drop held messages for one channel, or all channels when omitted. */
export function clearDetachedDMMessages(channelId?: string): void {
  if (channelId === undefined) {detachedDMMessages.clear();historyBuffers.clear();}
  else {detachedDMMessages.delete(channelId);historyBuffers.delete(channelId);}
}

let clearTypingTimers: (channelId?: string) => void = () => {};
export function clearDMTypingTimers(channelId?: string): void {
  clearTypingTimers(channelId);
}

export type DMWsSlice = {
  /** Last WS-deleted DM message ref. Snapshot consumers (DM search panel
   *  results) subscribe to this narrow field to drop rows that no longer
   *  exist, without depending on the loaded message window. */
  lastDeletedDM: { id: string; dm_channel_id: string } | null;

  handleDMChannelCreate: (channel: DMChannelWithUser) => void;
  handleDMMessageCreate: (message: DMMessage) => void;
  handleDMMessageUpdate: (message: DMMessage) => void;
  handleDMMessageDelete: (data: { id: string; dm_channel_id: string }) => void;
  handleDMReactionUpdate: (data: { dm_message_id: string; dm_channel_id: string; reactions: ReactionGroup[] }) => void;
  handleDMTypingStart: (channelId: string, username: string) => void;
  handleDMMessagePin: (data: { dm_channel_id: string; message: DMMessage }) => void;
  handleDMMessageUnpin: (data: { dm_channel_id: string; message_id: string }) => void;
  handleDMSettingsUpdate: (data: { dm_channel_id: string; action: string }) => void;
  handleDMChannelUpdate: (channel: DMChannelWithUser) => void;
  handleDMChannelStatusChange: (data: { dm_channel_id: string; status: "accepted" | "pending"; initiated_by: string | null }) => void;
  handleDMRequestAccept: (data: { dm_channel_id: string }) => void;
  handleDMRequestDecline: (data: { dm_channel_id: string }) => void;
  handleDMAuthorUpdate: (userId: string, patch: { display_name?: string | null; avatar_url?: string | null }) => void;
};

export const createDMWsSlice: StateCreator<
  DMStore,
  [],
  [],
  DMWsSlice
> = (set, get) => {
  const handleTyping = createTypingHandler(set);
  clearTypingTimers = handleTyping.clear;
  return ({
  lastDeletedDM: null,

  handleDMChannelCreate: (channel) => {
    set((state) => {
      if (state.channels.some((ch) => ch.id === channel.id)) return state;
      return { channels: [channel, ...state.channels] };
    });
  },

  handleDMMessageCreate: (message) => {
    bufferDMHistoryEvent(message);
    set((state) => {
      const updatedChannels = state.channels.map((ch) =>
        ch.id === message.dm_channel_id && newerDMSource(message,ch.last_message)
          ? {
              ...ch,
              last_message_at: message.created_at,
              // Inbox preview. `content` is the client-decrypted text for
              // E2EE messages (the REST list carries null for those).
              last_message: {
                id: message.id,
                source_sequence: message.source_sequence ?? (ch.last_message?.id === message.id ? ch.last_message.source_sequence : undefined),
                user_id: message.user_id,
                content: message.content,
                encryption_version: message.encryption_version,
                created_at: message.created_at,
              },
            }
          : ch
      );
      const sortedChannels = sortChannelsByActivity(updatedChannels);

      const typingUsers = { ...state.typingUsers };
      if (typingUsers[message.dm_channel_id]) {
        typingUsers[message.dm_channel_id] = typingUsers[message.dm_channel_id].filter(
          (u) => u !== message.author?.username
        );
      }

      const channelMessages = state.messagesByChannel[message.dm_channel_id];
      // Jumped-to window (tail not loaded): keep the preview/sort update but
      // hold the message back — fetchNewerMessages merges it at the tail.
      if (channelMessages && state.hasMoreAfterByChannel[message.dm_channel_id]) {
        const held = detachedDMMessages.get(message.dm_channel_id) ?? [];
        if (!held.some((m) => m.id === message.id)) {
          detachedDMMessages.set(message.dm_channel_id, [...held, message]);
        }
        return { channels: sortedChannels, typingUsers };
      }
      if (!channelMessages) {
        return { channels: sortedChannels, typingUsers };
      }

      if (channelMessages.some((m) => m.id === message.id)) {
        return { channels: sortedChannels, typingUsers };
      }

      return {
        channels: sortedChannels,
        messagesByChannel: {
          ...state.messagesByChannel,
          [message.dm_channel_id]: sortDMBySource([...channelMessages, message]),
        },
        typingUsers,
      };
    });
  },

  handleDMMessageUpdate: (message) => {
    bufferDMHistoryEvent(message);
    const held=detachedDMMessages.get(message.dm_channel_id);
    if(held)detachedDMMessages.set(message.dm_channel_id,held.map(item=>item.id===message.id?preserveDMSourceSequence(item,message):item));
    set((state) => ({
      messagesByChannel: updateMessageInRecord(
        state.messagesByChannel, message.dm_channel_id, message, preserveDMSourceSequence
      ),
      // The inbox preview must not go on showing the text before the edit.
      channels: state.channels.map((ch) =>
        ch.id === message.dm_channel_id && ch.last_message?.id === message.id
          ? { ...ch, last_message: { ...ch.last_message, content: message.content, encryption_version: message.encryption_version } }
          : ch
      ),
    }));
  },

  handleDMMessageDelete: (data) => {
    historyBuffers.get(data.dm_channel_id)?.messages.delete(data.id);
    historyBuffers.get(data.dm_channel_id)?.metadata.delete(data.id);
    const held = detachedDMMessages.get(data.dm_channel_id);
    if (held) detachedDMMessages.set(data.dm_channel_id, held.filter((m) => m.id !== data.id));
    set((state) => ({
      messagesByChannel: deleteMessageFromRecord(
        state.messagesByChannel, data.dm_channel_id, data.id
      ),
      // Drop the inbox preview if it pointed at the deleted message.
      channels: state.channels.map((ch) =>
        ch.id === data.dm_channel_id && ch.last_message?.id === data.id
          ? { ...ch, last_message: null }
          : ch
      ),
      lastDeletedDM: data,
    }));
  },

  handleDMReactionUpdate: (data) => {
    bufferDMMetadata(data.dm_channel_id,data.dm_message_id,{reactions:data.reactions});
    if(!get().messagesByChannel[data.dm_channel_id]?.some(message=>message.id===data.dm_message_id))return;
    set((state) => ({
      messagesByChannel: updateReactionInRecord(
        state.messagesByChannel, data.dm_channel_id, data.dm_message_id, data.reactions
      ),
    }));
  },

  handleDMTypingStart: handleTyping,

  handleDMMessagePin: (data) => {
    bufferDMMetadata(data.dm_channel_id,data.message.id,{is_pinned:true});
    set((state) => {
      const channelMessages = state.messagesByChannel[data.dm_channel_id];
      if (!channelMessages?.some(message=>message.id===data.message.id)) return state;

      return {
        messagesByChannel: {
          ...state.messagesByChannel,
          [data.dm_channel_id]: channelMessages.map((m) =>
            m.id === data.message.id ? { ...m, is_pinned: true } : m
          ),
        },
      };
    });
  },

  handleDMMessageUnpin: (data) => {
    bufferDMMetadata(data.dm_channel_id,data.message_id,{is_pinned:false});
    set((state) => {
      const channelMessages = state.messagesByChannel[data.dm_channel_id];
      if (!channelMessages?.some(message=>message.id===data.message_id)) return state;

      return {
        messagesByChannel: {
          ...state.messagesByChannel,
          [data.dm_channel_id]: channelMessages.map((m) =>
            m.id === data.message_id ? { ...m, is_pinned: false } : m
          ),
        },
      };
    });
  },

  handleDMSettingsUpdate: (data) => {
    const { dm_channel_id, action } = data;

    switch (action) {
      case "hidden":
        set((state) => ({
          channels: state.channels.filter((ch) => ch.id !== dm_channel_id),
          selectedDMId: state.selectedDMId === dm_channel_id ? null : state.selectedDMId,
        }));
        break;

      case "unhidden":
        get().fetchChannels();
        break;

      case "pinned":
        set((state) => ({
          channels: sortChannelsByActivity(
            state.channels.map((ch) =>
              ch.id === dm_channel_id ? { ...ch, is_pinned: true } : ch
            )
          ),
        }));
        break;

      case "unpinned":
        set((state) => ({
          channels: sortChannelsByActivity(
            state.channels.map((ch) =>
              ch.id === dm_channel_id ? { ...ch, is_pinned: false } : ch
            )
          ),
        }));
        break;

      case "muted":
        set((state) => ({
          channels: state.channels.map((ch) =>
            ch.id === dm_channel_id ? { ...ch, is_muted: true } : ch
          ),
        }));
        break;

      case "unmuted":
        set((state) => ({
          channels: state.channels.map((ch) =>
            ch.id === dm_channel_id ? { ...ch, is_muted: false } : ch
          ),
        }));
        break;
    }
  },

  handleDMChannelUpdate: (channel) => {
    set((state) => ({
      channels: state.channels.map((ch) =>
        ch.id === channel.id ? { ...ch, ...channel } : ch
      ),
    }));
  },

  handleDMChannelStatusChange: (data) => {
    set((state) => ({
      channels: state.channels.map((ch) =>
        ch.id === data.dm_channel_id ? { ...ch, status: data.status, initiated_by: data.initiated_by } : ch
      ),
    }));
  },

  handleDMRequestAccept: (data) => {
    set((state) => ({
      channels: state.channels.map((ch) =>
        ch.id === data.dm_channel_id ? { ...ch, status: "accepted" as const, initiated_by: null } : ch
      ),
    }));
  },

  handleDMRequestDecline: (data) => {
    useUIStore.getState().closeDMTab(data.dm_channel_id);
    set((state) => ({
      channels: state.channels.filter((ch) => ch.id !== data.dm_channel_id),
      selectedDMId: state.selectedDMId === data.dm_channel_id ? null : state.selectedDMId,
    }));
  },

  handleDMAuthorUpdate: (userId, patch) => {
    set((state) => {
      const { updated, changed: messagesChanged } = updateAuthorInRecord(
        state.messagesByChannel, userId, patch
      );

      let channelsChanged = false;
      const updatedChannels = state.channels.map((ch) => {
        if (ch.other_user?.id !== userId) return ch;
        channelsChanged = true;
        return { ...ch, other_user: { ...ch.other_user, ...patch } };
      });

      return (messagesChanged || channelsChanged)
        ? { messagesByChannel: updated, channels: updatedChannels }
        : state;
    });
  },
});
};
