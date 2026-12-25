import {useAuthStore} from '../stores/authStore';
import {useFriendStore} from '../stores/friendStore';
import {useDMStore} from '../stores/dmStore';
import {useGroupDMStore} from '../stores/groupDMStore';
import {getAuthGeneration} from '../api/client';
import type {ReactionGroup} from '../types';
import type {MediaScope} from '../utils/mediaVisibility';
import {reactionMediaScopes} from '../utils/reactionMediaPolicy';

type Source={reaction:ReactionGroup;sourceKind:'channel'|'dm'|'group';sourceChannelId:string};
/** Whose settings a reaction's picture follows. Part of its private label's identity. */
export function useReactionScopes({reaction,sourceKind,sourceChannelId}:Source):MediaScope[]{
 const viewerId=useAuthStore(state=>state.user?.id),generation=useAuthStore(()=>getAuthGeneration());
 const friends=useFriendStore(state=>state.friends),friendOwner=useFriendStore(state=>state.ownerId),friendGeneration=useFriendStore(state=>state.authGeneration),friendsStatus=useFriendStore(state=>state.friendsStatus);
 const friendsReady=!!viewerId&&friendOwner===viewerId&&friendGeneration===generation&&friendsStatus==="ready";
 const dms=useDMStore(state=>state.channels),dmOwner=useDMStore(state=>state.ownerId),dmGeneration=useDMStore(state=>state.authGeneration),dmLoading=useDMStore(state=>state.isLoading);
 const groups=useGroupDMStore(state=>state.groups),groupOwner=useGroupDMStore(state=>state.ownerId),groupGeneration=useGroupDMStore(state=>state.authGeneration),groupsReady=useGroupDMStore(state=>state.groupsReady);
 let participantIds:string[]=[],participantsReady=false;
 if(sourceKind==='dm'){
  const channel=dms.find(item=>item.id===sourceChannelId);
  participantsReady=!!viewerId&&dmOwner===viewerId&&dmGeneration===generation&&!dmLoading&&!!channel?.other_user?.id;
  if(participantsReady)participantIds=[viewerId!,channel!.other_user.id];
 }else if(sourceKind==='group'){
  const group=groups.find(item=>item.id===sourceChannelId);
  participantsReady=!!viewerId&&groupOwner===viewerId&&groupGeneration===generation&&groupsReady&&!!group?.members.some(member=>member.id===viewerId);
  if(participantsReady)participantIds=group!.members.map(member=>member.id);
 }
 const users=Array.isArray(reaction.users)?reaction.users:[];
 return reactionMediaScopes({kind:sourceKind,viewerId,users,count:reaction.count,friendIds:friends.map(friend=>friend.user_id),friendsReady,participantIds,participantsReady});
}
