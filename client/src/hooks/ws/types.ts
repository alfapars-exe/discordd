/**
 * Shared types for WS event handler modules.
 */

/**
 * Context passed to WS event handlers.
 * Contains send functions that require the active WebSocket reference.
 */
export type WSHandlerContext = {
  sendVoiceJoin: (channelId: string) => void;
};
