/* eslint-disable no-bitwise -- permissions are bits */
import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { StackActions, useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import * as channelApi from '../../../client/src/api/channels';
import { useChannelPermissionStore } from '../../../client/src/stores/channelPermissionStore';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useRoleStore, useRolesForServer } from '../../../client/src/stores/roleStore';
import type { Category, Channel } from '../../../client/src/types';
import { Permissions } from '../../../client/src/utils/permissions';
import type { Routes } from '../routes';
import { Button, Field, Heading, IconButton, Row } from '../ui/controls';
import { Segments, SelectRow, Slider } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { CategoryMenu, ChannelMenu, useDelete } from './ChannelMenu';
import { signs } from './ChannelRow';
import { Notice, ServerPage, tell, usePermission, useTitle } from './shared';

const channelPermissions = {
  permViewChannel: Permissions.ViewChannel,
  permSendMessages: Permissions.SendMessages,
  permReadMessages: Permissions.ReadMessages,
  permManageMessages: Permissions.ManageMessages,
  permConnect: Permissions.ConnectVoice,
  permSpeak: Permissions.Speak,
  permStream: Permissions.Stream,
  permMoveMembers: Permissions.MoveMembers,
  permMuteMembers: Permissions.MuteMembers,
  permDeafenMembers: Permissions.DeafenMembers,
};
/** The first four are all a text channel has. */
const permissionsOf = (channel: Channel) =>
  Object.entries(channelPermissions).slice(0, channel.type === 'voice' ? undefined : 4);

const refetch = (serverId: string) => useChannelStore.getState().fetchChannels(serverId);

/** The settings section with every channel and category. */
export function ChannelsSection({ serverId }: { serverId: string }) {
  const styles = useStyles();
  const { t } = useTranslation(['channels', 'settings', 'common']);
  const navigation = useNavigation();
  const [tab, setTab] = useState<'channels' | 'categories'>('channels');
  const [channel, setChannel] = useState<Channel | null>(null);
  const [category, setCategory] = useState<Category | null>(null);
  const groups = useChannelStore((s) => s.categories);
  const canManage = usePermission(serverId, Permissions.ManageChannels);
  const named = groups.filter((group) => group.category.id);
  if (!canManage) return <Notice text={t('settings:noPermission')} />;
  return (
    <>
      <Segments
        value={tab}
        onChange={setTab}
        testID="channels-tab"
        choices={[
          { value: 'channels', title: t('tabChannels') },
          { value: 'categories', title: t('tabCategories') },
        ]}
      />
      <View style={styles.form}>
        <Button
          title={t('createChannelOrCategory')}
          onPress={() => navigation.navigate('NewChannel', { serverId })}
          testID="new-channel"
        />
      </View>
      {tab === 'channels' &&
        [...named, ...groups.filter((group) => !group.category.id)].map((group) => (
          <View key={group.category.id}>
            <Heading>{group.category.name || t('channelNoCategory')}</Heading>
            {group.channels.map((one) => (
              <Line
                key={one.id}
                name={one.name}
                icon={signs[one.type]}
                onPress={() =>
                  navigation.navigate('ChannelSettings', { serverId, channelId: one.id })
                }
                onMore={() => setChannel(one)}
              />
            ))}
          </View>
        ))}
      {tab === 'categories' &&
        named.map(({ category: one }) => (
          <Line
            key={one.id}
            name={one.name}
            onPress={() =>
              navigation.navigate('CategorySettings', { serverId, categoryId: one.id })
            }
            onMore={() => setCategory(one)}
          />
        ))}
      {tab === 'categories' && !named.length && <Notice text={t('noCategoriesYet')} />}
      <ChannelMenu serverId={serverId} channel={channel} onClose={() => setChannel(null)} />
      <CategoryMenu serverId={serverId} category={category} onClose={() => setCategory(null)} />
    </>
  );
}

function Line({
  name,
  icon,
  onPress,
  onMore,
}: {
  name: string;
  icon?: (typeof signs)[Channel['type']];
  onPress: () => void;
  onMore: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  return (
    <View style={styles.line}>
      <View style={styles.grow}>
        <Row title={name} icon={icon} onPress={onPress} testID={`edit-${name}`} />
      </View>
      <IconButton
        icon="more"
        label={`${name}, ${t('menu')}`}
        onPress={onMore}
        testID={`more-${name}`}
      />
    </View>
  );
}

/** A name that is saved on its own; what someone else saves meanwhile does not undo the typing. */
function NameField({
  label,
  name,
  onSave,
}: {
  label: string;
  name: string;
  onSave: (name: string) => Promise<boolean>;
}) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const [draft, setDraft] = useState<string>();
  const [busy, setBusy] = useState(false);
  const value = draft ?? name;
  const save = async () => {
    setBusy(true);
    if (await onSave(value.trim())) setDraft((now) => (now === value ? undefined : now));
    setBusy(false);
  };
  return (
    <View style={styles.form}>
      <Field label={label} value={value} onChangeText={setDraft} maxLength={50} testID="name" />
      {value !== name && (
        <Button
          title={t('save')}
          busy={busy}
          disabled={!value.trim()}
          onPress={save}
          testID="save-name"
        />
      )}
    </View>
  );
}

export function ChannelSettingsScreen() {
  const { serverId } = useRoute<RouteProp<Routes, 'ChannelSettings'>>().params;
  return (
    <ServerPage serverId={serverId} needs={[Permissions.ManageChannels]}>
      <ChannelSettings />
    </ServerPage>
  );
}

function ChannelSettings() {
  const styles = useStyles();
  const { t } = useTranslation(['channels', 'phone']);
  const navigation = useNavigation();
  const { serverId, channelId } = useRoute<RouteProp<Routes, 'ChannelSettings'>>().params;
  const groups = useChannelStore((s) => s.categories);
  const loading = useChannelStore((s) => s.isLoading);
  const channel = groups.flatMap((group) => group.channels).find((one) => one.id === channelId);
  const remove = useDelete(serverId);
  const [busy, setBusy] = useState(false);
  useTitle(channel?.name ?? t('editChannel'));
  if (!channel) return <Notice busy={loading} text={loading ? undefined : t('channelDeleted')} />;

  const save = async (change: Parameters<typeof channelApi.updateChannel>[2]) => {
    setBusy(true);
    const res = await channelApi.updateChannel(serverId, channelId, change);
    if (res.success) await refetch(serverId);
    setBusy(false);
    tell(res.success, t('channelUpdated'), t('channelUpdateError'));
    return res.success;
  };
  return (
    <Page>
      <NameField label={t('channelName')} name={channel.name} onSave={(name) => save({ name })} />
      <SelectRow
        title={t('channelCategory')}
        value={channel.category_id ?? ''}
        choices={[
          { value: '', title: t('channelNoCategory') },
          ...groups
            .filter((group) => group.category.id)
            .map(({ category }) => ({ value: category.id, title: category.name })),
        ]}
        disabled={busy}
        onChange={(category_id) => void save({ category_id })}
        testID="channel-category"
      />
      {channel.type === 'voice' && (
        <Slider
          title={t('phone:servers.bitrate')}
          value={channel.bitrate || 384000}
          min={8000}
          max={384000}
          step={1000}
          show={(value) => `${value / 1000} kbps`}
          disabled={busy}
          onDone={(bitrate) => void save({ bitrate })}
          testID="bitrate"
        />
      )}
      <PermissionEditor serverId={serverId} channel={channel} />
      <View style={styles.form}>
        <Button
          title={t('deleteChannel')}
          kind="danger"
          onPress={async () => {
            if (await remove.channel(channel)) navigation.goBack();
          }}
          testID="delete-channel"
        />
      </View>
    </Page>
  );
}

type Choice = 'inherit' | 'allow' | 'deny';

/** What each role may do in one channel, where that differs from the server. */
function PermissionEditor({ serverId, channel }: { serverId: string; channel: Channel }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const roles = useRolesForServer(serverId);
  const overrides = useChannelPermissionStore((s) => s.overridesByChannel[channel.id]);
  // Reads the store again on every change of it.
  const status = useChannelPermissionStore((s) => s.getOverrideStatus(channel.id, serverId));
  const [picked, setPicked] = useState<string>();
  const [saving, setSaving] = useState(false);
  const store = useChannelPermissionStore.getState();
  const roleId = roles.some((role) => role.id === picked) ? picked : roles[0]?.id;
  const held = overrides?.find((one) => one.role_id === roleId) ?? { allow: 0, deny: 0 };

  useEffect(() => {
    void useRoleStore.getState().fetchRoles(serverId);
    void useChannelPermissionStore.getState().fetchOverrides(channel.id, serverId, true);
  }, [serverId, channel.id]);

  const choose = async (bit: number, choice: Choice) => {
    if (!roleId || saving) return;
    setSaving(true);
    const ok = await store.setOverride(
      channel.id,
      roleId,
      choice === 'allow' ? held.allow | bit : held.allow & ~bit,
      choice === 'deny' ? held.deny | bit : held.deny & ~bit,
      serverId,
    );
    setSaving(false);
    tell(ok, t('channelPermSaved'), t('channelPermSaveError'));
  };

  return (
    <>
      <Heading>{t(channel.type === 'voice' ? 'voicePermissions' : 'textPermissions')}</Heading>
      <Text style={styles.hint}>{t('channelPermDesc')}</Text>
      {!!roleId && (
        <SelectRow
          title={t('roles')}
          value={roleId}
          choices={roles.map((role) => ({ value: role.id, title: role.name }))}
          onChange={setPicked}
          testID="permission-role"
        />
      )}
      {status === 'error' ? (
        <Notice
          text={t('common:somethingWentWrong')}
          onRetry={() => void store.fetchOverrides(channel.id, serverId, true)}
        />
      ) : status !== 'ready' ? (
        <Notice busy />
      ) : (
        permissionsOf(channel).map(([key, bit]) => (
          <View key={key} style={styles.permission}>
            <Text style={styles.name}>{t(key)}</Text>
            <Text style={styles.detail}>{t(`${key}Desc`)}</Text>
            <Segments<Choice>
              value={held.allow & bit ? 'allow' : held.deny & bit ? 'deny' : 'inherit'}
              onChange={(choice) => void choose(bit, choice)}
              testID={key}
              choices={[
                { value: 'inherit', title: t('permOverrideInherit') },
                { value: 'allow', title: t('permOverrideAllow') },
                { value: 'deny', title: t('permOverrideDeny') },
              ]}
            />
          </View>
        ))
      )}
    </>
  );
}

export function CategorySettingsScreen() {
  const { serverId } = useRoute<RouteProp<Routes, 'CategorySettings'>>().params;
  return (
    <ServerPage serverId={serverId} needs={[Permissions.ManageChannels]}>
      <CategorySettings />
    </ServerPage>
  );
}

function CategorySettings() {
  const styles = useStyles();
  const { t } = useTranslation('channels');
  const navigation = useNavigation();
  const { serverId, categoryId } = useRoute<RouteProp<Routes, 'CategorySettings'>>().params;
  const loading = useChannelStore((s) => s.isLoading);
  const category = useChannelStore(
    (s) => s.categories.find((group) => group.category.id === categoryId)?.category,
  );
  const remove = useDelete(serverId);
  useTitle(t('renameCategory'));
  if (!category) return <Notice busy={loading} text={loading ? undefined : t('categoryDeleted')} />;
  return (
    <Page>
      <NameField
        label={t('categoryName')}
        name={category.name}
        onSave={async (name) => {
          const res = await channelApi.updateCategory(serverId, categoryId, { name });
          if (res.success) await refetch(serverId);
          tell(res.success, t('categoryUpdated'), t('categoryUpdateError'));
          return res.success;
        }}
      />
      <View style={styles.form}>
        <Button
          title={t('deleteCategory')}
          kind="danger"
          onPress={async () => {
            if (await remove.category(category)) navigation.goBack();
          }}
          testID="delete-category"
        />
      </View>
    </Page>
  );
}

export function NewChannelScreen() {
  const { serverId } = useRoute<RouteProp<Routes, 'NewChannel'>>().params;
  return (
    <ServerPage serverId={serverId} needs={[Permissions.ManageChannels]}>
      <NewChannel />
    </ServerPage>
  );
}

function NewChannel() {
  const styles = useStyles();
  const { t } = useTranslation('channels');
  const navigation = useNavigation();
  const { serverId, categoryId } = useRoute<RouteProp<Routes, 'NewChannel'>>().params;
  const groups = useChannelStore((s) => s.categories);
  const [kind, setKind] = useState<'channel' | 'category'>('channel');
  const [type, setType] = useState<'text' | 'voice' | 'audit'>('text');
  const [parent, setParent] = useState(categoryId ?? '');
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(false);
  const title = t(kind === 'channel' ? 'createChannel' : 'createCategory');
  useTitle(title);

  const create = async () => {
    setBusy(true);
    if (kind === 'category') {
      const res = await channelApi.createCategory(serverId, { name: name.trim() });
      if (res.success) await refetch(serverId);
      tell(res.success, t('categoryCreated'), t('categoryCreateError'));
      if (res.success) navigation.goBack();
    } else {
      const category_id = parent || undefined;
      const res = await channelApi.createChannel(serverId, {
        name: name.trim(),
        type,
        category_id,
      });
      if (res.success) await refetch(serverId);
      tell(res.success, t('channelCreated'), t('channelCreateError'));
      // Its permissions come next, as on the web.
      if (res.data)
        navigation.dispatch(
          StackActions.replace('ChannelSettings', { serverId, channelId: res.data.id }),
        );
    }
    setBusy(false);
  };
  return (
    <Page>
      {!categoryId && (
        <Segments
          value={kind}
          onChange={setKind}
          testID="new-kind"
          choices={[
            { value: 'channel', title: t('channel') },
            { value: 'category', title: t('category') },
          ]}
        />
      )}
      {kind === 'channel' && (
        <>
          <SelectRow
            title={t('channelType')}
            value={type}
            onChange={setType}
            testID="new-type"
            choices={(['text', 'voice', 'audit'] as const).map((value) => ({
              value,
              title: t(value),
              icon: signs[value],
            }))}
          />
          <SelectRow
            title={t('channelCategory')}
            value={parent}
            onChange={setParent}
            testID="new-parent"
            choices={[
              { value: '', title: t('channelNoCategory') },
              ...groups
                .filter((group) => group.category.id)
                .map(({ category }) => ({ value: category.id, title: category.name })),
            ]}
          />
        </>
      )}
      <View style={styles.form}>
        <Field
          label={t(kind === 'channel' ? 'channelName' : 'categoryName')}
          value={name}
          onChangeText={setName}
          maxLength={50}
          testID="new-name"
        />
        <Button
          title={title}
          busy={busy}
          disabled={!name.trim()}
          onPress={create}
          testID="create"
        />
      </View>
    </Page>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  line: { flexDirection: 'row', alignItems: 'center' },
  grow: { flex: 1 },
  hint: { paddingHorizontal: space[4], color: theme.muted },
  permission: { paddingTop: space[3] },
  name: { paddingHorizontal: space[4], color: theme.title, fontSize: 16 },
  detail: { paddingHorizontal: space[4], color: theme.muted, fontSize: 13 },
}));
