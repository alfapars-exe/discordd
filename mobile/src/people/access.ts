import { useEffect } from 'react';
import type { MemberWithRoles } from '../../../client/src/types';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useMembersForServer, useMemberStore } from '../../../client/src/stores/memberStore';
import { useRoleStore } from '../../../client/src/stores/roleStore';
import { hasPermission, Permissions, type Permission } from '../../../client/src/utils/permissions';

const nobody: MemberWithRoles[] = [];

/** The members of the given server, never of the active one in its place. */
export function useMembers(serverId?: string) {
  const members = useMembersForServer(serverId);
  return serverId ? members : nobody;
}

/** Keeps the members and roles of a server at hand while its page is open. */
export function useLoadedMembers(serverId?: string) {
  const members = useMembers(serverId);
  const status = useMemberStore((s) => (serverId ? s.statusByServer[serverId] : undefined));
  const load = (force = false) => {
    if (serverId) void useMemberStore.getState().fetchMembers(serverId, force);
  };
  useEffect(() => {
    if (!serverId) return;
    void useMemberStore.getState().fetchMembers(serverId);
    void useRoleStore.getState().fetchRoles(serverId);
  }, [serverId]);
  return { members, status, retry: () => load(true) };
}

export function useMe(serverId?: string) {
  const id = useAuthStore((s) => s.user?.id);
  return useMembers(serverId).find((member) => member.id === id);
}

export const isOwner = (member?: MemberWithRoles) => !!member?.roles.some((r) => r.is_owner);

/** The place of someone's highest role; the owner stands above every role. */
export const rankOf = (member?: MemberWithRoles) =>
  isOwner(member) ? Infinity : Math.max(0, ...(member?.roles.map((r) => r.position) ?? []));

/** What this account may do to a member of the server, as the server decides it. */
export function useAccess(serverId: string | undefined, userId: string) {
  const member = useMembers(serverId).find((other) => other.id === userId);
  const me = useMe(serverId);
  const may = (permission: Permission) => hasPermission(me?.effective_permissions ?? 0, permission);
  const above = !!me && !!member && me !== member && rankOf(member) < rankOf(me);
  return {
    member,
    me,
    nickname: !!member && (me === member || may(Permissions.ManageNicknames)),
    roles: above && may(Permissions.ManageRoles),
    timeout: above && may(Permissions.TimeoutMembers),
    kick: above && may(Permissions.KickMembers),
    ban: above && may(Permissions.BanMembers),
  };
}
