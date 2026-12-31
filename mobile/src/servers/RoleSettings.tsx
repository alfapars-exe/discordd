/* eslint-disable no-bitwise -- permissions are bits */
import { useEffect, useRef, useState } from 'react';
import { Pressable, Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useRoleStore, useRolesForServer } from '../../../client/src/stores/roleStore';
import type { Role } from '../../../client/src/types';
import { hasPermission, Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { Button, Field, Heading, IconButton, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Page } from '../ui/Screen';
import { radius, space, target, themed } from '../ui/theme';
import { Menu } from '../ui/Menu';
import { neighbour } from './order';
import { managers, Notice, ServerPage, tell, useMe, usePermission, useTitle } from './shared';

const P = Permissions;
const permissions: [string, (typeof P)[keyof typeof P]][] = [
  ['permAdmin', P.Admin],
  ['permManageChannels', P.ManageChannels],
  ['permManageRoles', P.ManageRoles],
  ['permKickMembers', P.KickMembers],
  ['permTimeoutMembers', P.TimeoutMembers],
  ['permManageNicknames', P.ManageNicknames],
  ['permBanMembers', P.BanMembers],
  ['permManageMessages', P.ManageMessages],
  ['permSendMessages', P.SendMessages],
  ['permReadMessages', P.ReadMessages],
  ['permViewChannel', P.ViewChannel],
  ['permConnect', P.ConnectVoice],
  ['permSpeak', P.Speak],
  ['permStream', P.Stream],
  ['permMoveMembers', P.MoveMembers],
  ['permMuteMembers', P.MuteMembers],
  ['permDeafenMembers', P.DeafenMembers],
  ['permManageInvites', P.ManageInvites],
  ['permManageEvents', P.ManageEvents],
  ['permUseSoundboard', P.UseSoundboard],
  ['permManageSoundboard', P.ManageSoundboard],
  ['permManageExpressions', P.ManageExpressions],
  ['permUseEntranceSound', P.UseEntranceSound],
  ['permManageApplications', P.ManageApplications],
];
/** The web client's choices. */
const colors =
  '1ABC9C 2ECC71 3498DB 9B59B6 E91E63 F1C40F E67E22 E74C3C 95A5A6 607D8B 11806A 1F8B4C 206694 71368A AD1457 C27C0E A84300 992D22 979C9F 546E7A'
    .split(' ')
    .map((hex) => `#${hex}`);
const newRole = {
  name: 'New Role',
  color: '#99AAB5',
  permissions: P.SendMessages | P.ReadMessages | P.ConnectVoice | P.Speak,
};

/** Up to which position this person may change roles: only those below their own. */
function useRank(serverId: string): number {
  const roles = useMe(serverId)?.roles ?? [];
  if (roles.some((role) => role.is_owner)) return Infinity;
  return Math.max(0, ...roles.map((role) => role.position));
}

/** The settings section with the roles, the highest first. */
export function RolesSection({ serverId }: { serverId: string }) {
  const styles = useStyles();
  const { t } = useTranslation(['settings', 'phone']);
  const navigation = useNavigation();
  const roles = useRolesForServer(serverId);
  const canManage = usePermission(serverId, P.ManageRoles);
  const rank = useRank(serverId);
  const [busy, setBusy] = useState(false);
  const [moving, setMoving] = useState<Role | null>(null);
  const [asked, setAsked] = useState(false);
  const movable = roles.filter((r) => !r.is_owner && !r.is_default && r.position < rank);
  const movableIds = movable.map((role) => role.id);
  const [dragged, setDragged] = useState<string[]>();
  const drag = useRef({ from: 0, y: 0, height: 1 });
  const shown = dragged
    ? roles.map((role) => {
        const id = dragged[movableIds.indexOf(role.id)];
        return roles.find((one) => one.id === id) ?? role;
      })
    : roles;
  const store = useRoleStore.getState();
  useEffect(() => {
    void useRoleStore
      .getState()
      .fetchRoles(serverId)
      .finally(() => setAsked(true));
  }, [serverId]);

  const create = async () => {
    setBusy(true);
    const ok = await store.createRole(newRole);
    setBusy(false);
    tell(ok, t('roleCreated'), t('roleSaveError'));
    const roleId = useRoleStore.getState().selectedRoleId;
    if (ok && roleId) navigation.navigate('RoleSettings', { serverId, roleId });
  };
  const reorder = async (ids: string[]) => {
    // 1 is the default role's; the highest number is the highest role.
    const order = ids.map((id, index) => ({ id, position: 2 + ids.length - 1 - index }));
    const ok = await store.reorderRoles(order);
    if (!ok) tell(false, '', t('roleReorderError'));
    return ok;
  };
  const dragTo = (id: string, y: number) => {
    const { from, y: start, height } = drag.current;
    const rest = movableIds.filter((one) => one !== id);
    const to = Math.min(rest.length, Math.max(0, from + Math.round((y - start) / height)));
    setDragged([...rest.slice(0, to), id, ...rest.slice(to)]);
  };
  const drop = async () => {
    if (dragged && dragged.join() !== movableIds.join()) await reorder(dragged);
    setDragged(undefined);
  };
  const move = (step: 1 | -1, testID: string, title: string) => {
    const ids = moving && neighbour(movableIds, moving.id, step);
    return {
      title,
      testID,
      keepOpen: true,
      disabled: !ids,
      onPress: async () => {
        if (ids && !(await reorder(ids))) setMoving(null);
      },
    };
  };

  return (
    <>
      {canManage && (
        <View style={styles.form}>
          <Button title={t('createRole')} busy={busy} onPress={create} testID="create-role" />
        </View>
      )}
      {!roles.length &&
        (asked ? (
          <Notice
            text={t('common:somethingWentWrong')}
            onRetry={() => void store.fetchRoles(serverId)}
          />
        ) : (
          <Notice busy />
        ))}
      {shown.map((role) => (
        <View
          key={role.id}
          onLayout={({ nativeEvent }) => {
            drag.current.height = nativeEvent.layout.height;
          }}
          style={styles.line}
        >
          <View style={styles.grow}>
            <Row
              title={role.name}
              start={<View style={[styles.dot, { backgroundColor: role.color }]} />}
              onPress={() => navigation.navigate('RoleSettings', { serverId, roleId: role.id })}
              testID={`role-${role.name}`}
            />
          </View>
          {canManage && movable.length > 1 && movable.includes(role) && (
            <>
              <IconButton
                icon="more"
                label={`${role.name}, ${t('common:menu')}`}
                onPress={() => setMoving(role)}
                testID={`more-${role.name}`}
              />
              {/* Screen readers have the menu beside it. */}
              <View
                accessibilityElementsHidden
                importantForAccessibility="no-hide-descendants"
                onStartShouldSetResponder={() => true}
                onResponderTerminationRequest={() => false}
                onResponderGrant={({ nativeEvent }) => {
                  drag.current.from = movableIds.indexOf(role.id);
                  drag.current.y = nativeEvent.pageY;
                  return true; // keeps Android from scrolling the page instead
                }}
                onResponderMove={({ nativeEvent }) => dragTo(role.id, nativeEvent.pageY)}
                onResponderRelease={() => void drop()}
                onResponderTerminate={() => setDragged(undefined)}
                style={styles.grip}
                testID={`drag-${role.name}`}
              >
                <Icon name="grip" />
              </View>
            </>
          )}
        </View>
      ))}
      <Menu
        open={!!moving}
        onClose={() => setMoving(null)}
        title={moving?.name}
        items={[
          move(-1, 'role-up', t('phone:servers.moveUp')),
          move(1, 'role-down', t('phone:servers.moveDown')),
        ]}
      />
    </>
  );
}

export function RoleScreen() {
  const { t } = useTranslation('settings');
  const { serverId, roleId } = useRoute<RouteProp<Routes, 'RoleSettings'>>().params;
  const role = useRolesForServer(serverId).find((one) => one.id === roleId);
  useTitle(role?.name ?? t('roles'));
  return (
    <ServerPage serverId={serverId} needs={managers}>
      <Page>
        {role ? <RoleEditor serverId={serverId} role={role} /> : <Notice text={t('roleDeleted')} />}
      </Page>
    </ServerPage>
  );
}

type Draft = Partial<Pick<Role, 'name' | 'color' | 'mentionable' | 'permissions'>>;

function RoleEditor({ serverId, role }: { serverId: string; role: Role }) {
  const styles = useStyles();
  const { t } = useTranslation(['settings', 'phone']);
  const navigation = useNavigation();
  const confirm = useConfirm();
  const canManage = usePermission(serverId, P.ManageRoles);
  const held = useMe(serverId)?.effective_permissions ?? 0;
  const rank = useRank(serverId);
  const [draft, setDraft] = useState<Draft>({});
  const [busy, setBusy] = useState(false);

  // The owner's role keeps every permission; only the owner may dress it differently.
  const full = !!canManage && !role.is_owner && role.position < rank;
  const looks = full || (role.is_owner && rank === Infinity);
  const shown = { ...role, ...draft };
  const changes = Object.fromEntries(
    Object.entries(draft).filter(([key, value]) => role[key as keyof Draft] !== value),
  ) as Draft;
  const validColor = /^#[\da-f]{6}$/i.test(shown.color);
  const change = (part: Draft) => setDraft((now) => ({ ...now, ...part }));

  const save = async () => {
    setBusy(true);
    const ok = await useRoleStore.getState().updateRole(role.id, changes);
    setBusy(false);
    if (ok)
      setDraft(
        (now) =>
          Object.fromEntries(
            Object.entries(now).filter(([key, value]) => changes[key as keyof Draft] !== value),
          ) as Draft,
      );
    tell(ok, t('roleSaved'), t('roleSaveError'));
  };
  const remove = async () => {
    const title = t('deleteRole');
    const message = t('confirmDeleteRole', { name: role.name });
    if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return;
    const ok = await useRoleStore.getState().deleteRole(role.id);
    tell(ok, t('roleDeleted'), t('roleSaveError'));
    if (ok) navigation.goBack();
  };

  let hint: string | undefined;
  if (role.is_owner) hint = t(looks ? 'ownerRoleEditHint' : 'ownerRoleWarning');
  else if (!full) hint = t('roleCannotEdit');
  else if (role.is_default) hint = t('defaultRoleWarning');
  return (
    <>
      {!!hint && (
        <Text style={styles.hint} testID="role-hint">
          {hint}
        </Text>
      )}
      <View style={styles.form}>
        <Field
          label={t('roleName')}
          value={shown.name}
          editable={looks}
          onChangeText={(name) => change({ name })}
          maxLength={50}
          testID="role-name"
        />
        <Field
          label={t('roleColor')}
          value={shown.color}
          editable={looks}
          autoCapitalize="none"
          autoCorrect={false}
          onChangeText={(color) => change({ color })}
          error={validColor ? null : t('phone:servers.colorForm')}
          maxLength={7}
          testID="role-color"
        />
      </View>
      {looks && (
        <View style={styles.colors}>
          {colors.map((color) => (
            <Pressable
              key={color}
              accessibilityRole="button"
              accessibilityLabel={`${t('roleColor')} ${color}`}
              accessibilityState={{ selected: shown.color.toUpperCase() === color }}
              onPress={() => change({ color })}
              style={styles.colorTouch}
              testID={`color-${color}`}
            >
              <View
                style={[
                  styles.color,
                  { backgroundColor: color },
                  shown.color.toUpperCase() === color && styles.chosen,
                ]}
              />
            </Pressable>
          ))}
        </View>
      )}
      <SwitchRow
        title={t('roleMentionable')}
        detail={t('roleMentionableDesc')}
        value={shown.mentionable}
        disabled={!looks}
        onChange={(mentionable) => change({ mentionable })}
        testID="mentionable"
      />
      <Heading>{t('permissions')}</Heading>
      {permissions.map(([key, bit]) => {
        const on = role.is_owner || (shown.permissions & bit) !== 0;
        return (
          <SwitchRow
            key={key}
            title={t(key)}
            detail={t(bit === P.Admin && on ? 'permAdminWarning' : `${key}Desc`)}
            value={on}
            // Nobody gives away what they do not have themselves.
            disabled={!full || (!on && !hasPermission(held, bit))}
            onChange={(value) =>
              change({ permissions: value ? shown.permissions | bit : shown.permissions & ~bit })
            }
            testID={key}
          />
        );
      })}
      {looks && (
        <View style={styles.form}>
          <Button
            title={t('saveChanges')}
            busy={busy}
            disabled={!Object.keys(changes).length || !shown.name.trim() || !validColor}
            onPress={save}
            testID="save-role"
          />
          {full && !role.is_default && (
            <Button
              title={t('deleteRole')}
              kind="danger"
              onPress={() => void remove()}
              testID="delete-role"
            />
          )}
        </View>
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  line: { flexDirection: 'row', alignItems: 'center' },
  grow: { flex: 1 },
  grip: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
  },
  dot: { width: 16, height: 16, borderRadius: 8 },
  hint: { padding: space[4], paddingBottom: 0, color: theme.warning },
  colors: { flexDirection: 'row', flexWrap: 'wrap', paddingHorizontal: space[3] },
  colorTouch: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
  },
  color: { width: 32, height: 32, borderRadius: radius.control },
  chosen: { borderWidth: 3, borderColor: theme.title },
}));
