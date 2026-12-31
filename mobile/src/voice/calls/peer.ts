import { useAuthStore } from '../../../../client/src/stores/authStore';
import type { P2PCall } from '../../../../client/src/types';

/** The other person of a call. */
export function peerOf(call: P2PCall) {
  const outgoing = call.caller_id === useAuthStore.getState().user?.id;
  return outgoing
    ? {
        id: call.receiver_id,
        name: call.receiver_display_name ?? call.receiver_username,
        avatar: call.receiver_avatar,
      }
    : {
        id: call.caller_id,
        name: call.caller_display_name ?? call.caller_username,
        avatar: call.caller_avatar,
      };
}

/** How long a call has been going, as 05:09. */
export const clock = (seconds: number) =>
  [Math.floor(seconds / 60), seconds % 60].map((part) => String(part).padStart(2, '0')).join(':');
