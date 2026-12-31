import { dmSourceSequence } from "../utils/dmSourceOrder";
import type {DMMessage} from "../types/dm";
import type {E2EEPayload} from "./e2eePayload";
import * as storage from "./keyStorage";
import { completeMessageDeletion } from "../utils/completeMessageDeletion";
import { publishForgottenText } from "./cachedMessageDeletions";
import {groupAttachmentKeyIndex} from "../utils/groupAttachmentKeys";

/** Source identity for local cache reuse, not a sender-authentication claim. */
export async function dmMessageCacheTag(message:DMMessage):Promise<string>{
  const source=JSON.stringify([message.dm_channel_id,message.id,message.user_id,message.sender_device_id,message.ciphertext,message.e2ee_metadata??null]);
  const hash=await crypto.subtle.digest("SHA-256",new TextEncoder().encode(source));
  return `dm-v1:${Array.from(new Uint8Array(hash),byte=>byte.toString(16).padStart(2,"0")).join("")}`;
}

export async function cacheDMMessage(message:DMMessage,payload:E2EEPayload,isCurrent:()=>boolean):Promise<void>{
  if(!isCurrent())return;const tag=await dmMessageCacheTag(message);if(!isCurrent())return;
  await storage.cacheDecryptedMessage({messageId:message.id,channelId:"",dmChannelId:message.dm_channel_id,senderUserId:message.user_id,sourceSequence:dmSourceSequence(message.source_sequence)?.toString(),applicationId:message.application_id === message.user_id ? message.application_id : undefined,content:payload.content,fileKeys:payload.file_keys,encryptedSourceTag:tag,sourceEditedAt:message.edited_at??undefined,timestamp:new Date(message.created_at).getTime()},isCurrent);
}

export async function readDMMessageCache(message:DMMessage,isCurrent:()=>boolean):Promise<E2EEPayload|null>{
  if(!isCurrent())return null;const cached=await storage.getCachedDecryptedMessage(message.id);if(!isCurrent()||!cached)return null;
  if(cached.messageId!==message.id||cached.dmChannelId!==message.dm_channel_id||cached.channelId!==""||typeof cached.content!=="string")return null;
  const tag=await dmMessageCacheTag(message);if(!isCurrent())return null;
  // Preserve old unedited text-only history without silently trusting it for
  // a later edit or attachment-key lookup. Reading never deletes a record.
  const legacy=!cached.encryptedSourceTag&&!message.edited_at&&!message.attachments?.length;
  if(cached.encryptedSourceTag!==tag&&!legacy)return null;
  for(const [position,attachment]of (message.attachments??[]).entries()){
    const index=groupAttachmentKeyIndex(attachment,position);if(index===undefined||!Array.isArray(cached.fileKeys)||!cached.fileKeys[index])return null;
  }
  return {content:cached.content,file_keys:cached.fileKeys};
}

/** Deletes the kept text that an edit replaced, for an edit that cannot be read here.
 * A text of unknown version may already be the edited one, unless the edit has just arrived. */
export async function forgetOutdatedDMMessage(message:DMMessage,isCurrent:()=>boolean,justEdited=false):Promise<void>{
  if(!message.edited_at||!isCurrent())return;
  try{
    const cached=await storage.getCachedDecryptedMessage(message.id);
    if(!cached||cached.dmChannelId!==message.dm_channel_id||cached.channelId!=="")return;
    if(!cached.encryptedSourceTag&&!justEdited)return;
    if(cached.sourceEditedAt&&Date.parse(cached.sourceEditedAt)>Date.parse(message.edited_at))return;
    if(cached.encryptedSourceTag===await dmMessageCacheTag(message))return;
    await completeMessageDeletion([()=>publishForgottenText(message.dm_channel_id,message.id)],
      async()=>{await storage.deleteCachedDMMessage(message.id,message.dm_channel_id,isCurrent)},
      isCurrent,{kind:"dm",channelId:message.dm_channel_id});
  }catch{if(isCurrent())console.warn("[dmMessageCache] outdated text cleanup failed")}
}
