import type {ReactNode} from 'react';
import {useAuthStore} from '../../stores/authStore';
import {useReactionScopes} from '../../hooks/useReactionScopes';
import type {ReactionGroup} from '../../types';
import {parseReactionKey,emojiAnimatedUrl,emojiStaticUrl} from '../../utils/expressionTokens';
import UnclassifiedMediaGate from './UnclassifiedMediaGate';

type Props={reaction:ReactionGroup;sourceKind:'channel'|'dm'|'group';sourceChannelId:string;messageId:string;revision:string;messageAuthorId?:string;render:(visible:boolean)=>ReactNode};
/** Presentation controls remain siblings of the reaction toggle, never inside
 * its button. The message author does not determine reaction attribution. */
export default function ReactionMediaGate({reaction,sourceKind,sourceChannelId,messageId,revision,messageAuthorId,render}:Props){
 const viewerId=useAuthStore(state=>state.user?.id);
 const scopes=useReactionScopes({reaction,sourceKind,sourceChannelId});
 const users=Array.isArray(reaction.users)?reaction.users:[];
 const parsed=parseReactionKey(reaction.emoji);
 if(!parsed.custom)return render(true);
 if(!sourceChannelId||!messageId)return render(false);
 // The existing annotation API does not support own-authored source messages.
 // This capability check does not exempt their reactions from local filtering.
 const identity=JSON.stringify([sourceKind,sourceChannelId,messageId,'reaction',reaction.emoji,[...users].sort(),reaction.count,scopes]);
 return <UnclassifiedMediaGate privateConversation={sourceKind!=='channel'} sourceKind={sourceKind} sourceChannelId={sourceChannelId} messageId={messageId} revision={revision}
  identity={identity} annotationsEnabled={!!messageAuthorId&&messageAuthorId!==viewerId} mediaScopes={scopes} mediaInputs={[{url:parsed.animated?emojiAnimatedUrl(parsed.id):emojiStaticUrl(parsed.id),mimeType:parsed.animated?'image/gif':'image/png'}]} renderContent={render}/>;
}
