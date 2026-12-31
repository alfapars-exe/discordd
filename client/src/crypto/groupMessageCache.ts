import type { GroupDMMessage } from "../types/groupDM";
import type { E2EEPayload } from "./e2eePayload";
import type { CachedDecryptedMessage } from "./types";
import { publishForgottenText } from "./cachedMessageDeletions";
import * as keyStorage from "./keyStorage";
import {dmSourceSequence} from "../utils/dmSourceOrder";

export const groupCacheScope=(groupId:string)=>`group:${groupId}`;

/** Call only after ciphertext/group cache affinity passed; never replace server metadata. */
export function restoreGroupSourceSequence(message:GroupDMMessage,cachedSequence:unknown):GroupDMMessage{
  const sequence=dmSourceSequence(cachedSequence);
  return message.source_sequence===undefined&&sequence!==null?{...message,source_sequence:sequence.toString()}:message;
}

/** Cache identity, not a sender-authentication claim. Ciphertext changes even
 * when two edits share the same server timestamp or encoded length. */
export async function groupMessageCacheTag(message:GroupDMMessage):Promise<string> {
  const source=JSON.stringify([message.group_id,message.id,message.user_id,message.sender_device_id,message.key_epoch,message.ciphertext]);
  const hash=await crypto.subtle.digest("SHA-256",new TextEncoder().encode(source));
  return `group-v1:${Array.from(new Uint8Array(hash),byte=>byte.toString(16).padStart(2,"0")).join("")}`;
}

export async function cacheGroupMessage(message:GroupDMMessage,payload:E2EEPayload,isCurrent:()=>boolean,tag?:string):Promise<void> {
  if(!isCurrent())return;
  const sourceTag=tag??await groupMessageCacheTag(message);
  if(!isCurrent())return;
  await keyStorage.cacheDecryptedMessage({messageId:message.id,channelId:"",dmChannelId:groupCacheScope(message.group_id),senderUserId:message.user_id,sourceSequence:dmSourceSequence(message.source_sequence)?.toString(),content:payload.content,timestamp:new Date(message.created_at).getTime(),encryptedSourceTag:sourceTag,fileKeys:payload.file_keys},isCurrent);
}

/** An edit replaced this text but cannot be read here. The emptied record still says there was one. */
export async function emptyOutdatedGroupMessage(cached:CachedDecryptedMessage,isCurrent:()=>boolean):Promise<void> {
  // The answer to our own edit may have stored the new text since.
  const now=await keyStorage.getCachedDecryptedMessage(cached.messageId);
  if(!now||now.encryptedSourceTag!==cached.encryptedSourceTag)return;
  await keyStorage.cacheDecryptedMessage({...cached,content:"",fileKeys:undefined,encryptedSourceTag:"group-v1:outdated"},isCurrent);
  if(isCurrent()&&cached.dmChannelId)publishForgottenText(cached.dmChannelId,cached.messageId);
}

/** The kept messages a contiguous part of the server's history no longer has: they were deleted.
 * `kept` must have been read before that part was asked for. A side without a bound reaches the end. */
export function missingFromHistory(kept:Map<string,bigint>,present:readonly GroupDMMessage[],bounds:{after?:string;before?:string}):string[] {
  const ids=new Set(present.map(message=>message.id));
  const after=dmSourceSequence(bounds.after),before=dmSourceSequence(bounds.before);
  // Older servers do not tell the order; then nothing can be concluded.
  if(present.some(message=>dmSourceSequence(message.source_sequence)===null)||("after" in bounds&&after===null)||("before" in bounds&&before===null))return [];
  return [...kept].filter(([id,sequence])=>!ids.has(id)&&(after===null||sequence>after)&&(before===null||sequence<before)).map(([id])=>id);
}
