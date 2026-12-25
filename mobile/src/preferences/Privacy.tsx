import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { useMemberStore } from '../../../client/src/stores/memberStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { Button, Field, Heading, Row, SwitchRow } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { useAccountChoice } from './account';
import { useChoices } from './choices';
import { Form, Note, SyncStatus } from './parts';

type Media = 'show' | 'blur' | 'block';
type MediaChoices = { friendDMs?: Media; otherDMs?: Media; channels?: Media };
type FriendRequests = { everyone: boolean; mutual: boolean; server: boolean };
type PrivacyChoices = {
  sensitiveMedia: MediaChoices;
  disturbingMedia: MediaChoices;
  spamFilter: 'all' | 'nonfriends' | 'off';
  serverDMDefault: boolean;
  serverDMOverrides: Record<string, boolean>;
  friendRequests: FriendRequests;
  personalizedFriendMessages: boolean;
  ignoredUsers: Record<string, boolean>;
  profileAudience: 'all_servers' | 'small_servers' | 'friends_only';
  clipVoiceConsent: boolean;
  experiencePersonalization: boolean;
  shareProfileUpdates: boolean;
  shareOnlineUpdates: boolean;
  shareStreamUpdates: boolean;
  improvementTelemetry: boolean;
};
/** The choices that are on or off, with what holds until the person decides. */
const consents = [
  ['clipVoiceConsent', 'clipVoiceConsent', false],
  ['experiencePersonalization', 'personalization', false],
  ['shareProfileUpdates', 'profileUpdates', true],
  ['shareOnlineUpdates', 'shareOnlineUpdates', true],
  ['shareStreamUpdates', 'shareStreamUpdates', false],
  ['improvementTelemetry', 'telemetry', false],
] as const;

const usePrivacy = () => useChoices<PrivacyChoices>('privacy');
const contains = (text: string, part: string) =>
  text.toLocaleLowerCase().includes(part.trim().toLocaleLowerCase());

export function Privacy() {
  const { t } = useTranslation('settings');
  const [chosen, change] = usePrivacy();
  return (
    <>
      <SyncStatus />
      <Note>{t('privacyControls.essential')}</Note>
      <Heading>{t('privacyControls.contentFilters')}</Heading>
      <MediaFilter kind="sensitiveMedia" />
      <MediaFilter kind="disturbingMedia" />
      <SelectRow
        title={t('privacyControls.spamFilter')}
        value={chosen.spamFilter ?? 'nonfriends'}
        choices={[
          { value: 'all', title: t('privacyControls.spamAll') },
          { value: 'nonfriends', title: t('privacyControls.spamNonfriends') },
          { value: 'off', title: t('privacyControls.spamOff') },
        ]}
        onChange={(spamFilter) => change({ spamFilter })}
        testID="privacy-spamFilter"
      />
      <DirectMessages />
      <FriendRequestRules />
      <Ignored />
      <Heading>{t('privacyControls.title')}</Heading>
      <SelectRow
        title={t('privacyControls.profileAudience')}
        value={chosen.profileAudience ?? 'all_servers'}
        choices={[
          { value: 'all_servers', title: t('privacyControls.profileAudienceAll') },
          { value: 'small_servers', title: t('privacyControls.profileAudienceSmall') },
          { value: 'friends_only', title: t('privacyControls.profileAudienceFriends') },
        ]}
        onChange={(profileAudience) => change({ profileAudience })}
        testID="privacy-profileAudience"
      />
      <Note>{t('privacyControls.profileAudienceHint')}</Note>
      {consents.map(([field, name, byDefault]) => (
        <SwitchRow
          key={field}
          title={t(`privacyControls.${name}`)}
          detail={t(`privacyControls.${name}Hint`)}
          value={chosen[field] ?? byDefault}
          onChange={(value) => change({ [field]: value })}
          testID={`privacy-${field}`}
        />
      ))}
    </>
  );
}

function MediaFilter({ kind }: { kind: 'sensitiveMedia' | 'disturbingMedia' }) {
  const { t } = useTranslation('settings');
  const [chosen, change] = usePrivacy();
  const choices = [
    { value: 'show', title: t('privacyControls.mediaShow') },
    { value: 'blur', title: t('privacyControls.mediaBlur') },
    { value: 'block', title: t('privacyControls.mediaBlock') },
  ] as const;
  return (
    <>
      <Note>{t(`privacyControls.${kind}`)}</Note>
      {(['friendDMs', 'otherDMs', 'channels'] as const).map((place) => (
        <SelectRow
          key={place}
          title={t(`privacyControls.mediaScope${place[0]!.toUpperCase()}${place.slice(1)}`)}
          value={chosen[kind]?.[place] ?? (place === 'friendDMs' ? 'show' : 'blur')}
          choices={choices}
          onChange={(value) => change({ [kind]: { [place]: value } })}
          testID={`privacy-${kind}-${place}`}
        />
      ))}
    </>
  );
}

function DirectMessages() {
  const { t } = useTranslation('settings');
  const [chosen, change] = usePrivacy();
  const from = useAuthStore((s) => s.user?.dm_privacy);
  const { saving, save } = useAccountChoice();
  const servers = useServerStore((s) => s.servers);
  const [search, setSearch] = useState('');
  const own = chosen.serverDMOverrides ?? {};
  return (
    <>
      <Heading>{t('dmPrivacy')}</Heading>
      <SelectRow
        title={t('dmPrivacy')}
        value={from ?? 'message_request'}
        choices={[
          { value: 'everyone', title: t('dmPrivacyEveryone') },
          { value: 'message_request', title: t('dmPrivacyMessageRequest') },
          { value: 'friends_only', title: t('dmPrivacyFriendsOnly') },
        ]}
        disabled={saving}
        onChange={(dm_privacy) => void save({ dm_privacy })}
        testID="privacy-dm"
      />
      <Note>{t('dmPrivacyHint')}</Note>
      <SwitchRow
        title={t('privacyControls.serverDMDefault')}
        detail={t('privacyControls.serverDMDefaultHint')}
        value={chosen.serverDMDefault !== false}
        onChange={(serverDMDefault) => change({ serverDMDefault })}
        testID="privacy-serverDMDefault"
      />
      <Note>{t('privacyControls.serverDMOverrides', { count: Object.keys(own).length })}</Note>
      <Form>
        <Field
          label={t('privacyControls.searchServers')}
          value={search}
          onChangeText={setSearch}
          testID="privacy-server-search"
        />
      </Form>
      {servers
        .filter((server) => contains(server.name, search))
        .map((server) => {
          const allowed = own[server.id];
          const choices = [
            { value: 'true', title: t('privacyControls.serverAllow') },
            { value: 'false', title: t('privacyControls.serverDeny') },
          ];
          // The server keeps a choice once made: there is no way back to the default.
          if (allowed === undefined) {
            choices.unshift({ value: 'default', title: t('privacyControls.serverUsesDefault') });
          }
          return (
            <SelectRow
              key={server.id}
              title={server.name}
              value={String(allowed ?? 'default')}
              choices={choices}
              onChange={(value) => {
                if (value === 'default') return;
                change({ serverDMOverrides: { [server.id]: value === 'true' } });
              }}
              testID={`privacy-server-${server.id}`}
            />
          );
        })}
    </>
  );
}

const everyone: FriendRequests = { everyone: true, mutual: true, server: true };

function FriendRequestRules() {
  const { t } = useTranslation('settings');
  const [chosen, change] = usePrivacy();
  const rules = chosen.friendRequests ?? everyone;
  return (
    <>
      <Heading>{t('privacyControls.friendRequests')}</Heading>
      <Note>{t('privacyControls.friendRequestsHint')}</Note>
      {(['everyone', 'mutual', 'server'] as const).map((rule) => (
        <SwitchRow
          key={rule}
          title={t(`privacyControls.friendRequest${rule[0]!.toUpperCase()}${rule.slice(1)}`)}
          value={rules[rule] === true}
          // All three together: once one is stored, a missing one counts as off.
          onChange={(value) => change({ friendRequests: { ...rules, [rule]: value } })}
          testID={`privacy-friend-${rule}`}
        />
      ))}
      <SwitchRow
        title={t('privacyControls.personalizedFriendMessages')}
        detail={t('privacyControls.personalizedFriendMessagesHint')}
        value={chosen.personalizedFriendMessages !== false}
        onChange={(personalizedFriendMessages) => change({ personalizedFriendMessages })}
        testID="privacy-personalizedFriendMessages"
      />
    </>
  );
}

function Ignored() {
  const { t } = useTranslation('settings');
  const [chosen, change] = usePrivacy();
  const [search, setSearch] = useState('');
  const friends = useFriendStore((s) => s.friends);
  const conversations = useDMStore((s) => s.channels);
  const members = useMemberStore((s) => s.membersByServer);
  const nameOf = (id: string) => {
    const user =
      Object.values(members)
        .flat()
        .find((member) => member.id === id) ??
      conversations.find(({ other_user }) => other_user?.id === id)?.other_user;
    const friend = friends.find(({ user_id }) => user_id === id);
    return user?.display_name || user?.username || friend?.display_name || friend?.username || id;
  };
  const people = Object.entries(chosen.ignoredUsers ?? {})
    .filter(([, ignored]) => ignored)
    .map(([id]) => ({ id, name: nameOf(id) }))
    .filter(({ id, name }) => contains(id, search) || contains(name, search));
  return (
    <>
      <Heading>{t('privacyControls.ignoredUsers')}</Heading>
      <Note>{t('privacyControls.ignoredUsersHint')}</Note>
      <Form>
        <Field
          label={t('privacyControls.searchIgnoredUsers')}
          value={search}
          onChangeText={setSearch}
          testID="privacy-ignored-search"
        />
      </Form>
      {people.length === 0 && <Note>{t('privacyControls.noIgnoredUsers')}</Note>}
      {people.map(({ id, name }) => (
        <Row
          key={id}
          title={name}
          end={
            <Button
              title={t('privacyControls.unignore')}
              kind="plain"
              onPress={() => change({ ignoredUsers: { [id]: false } })}
              testID={`unignore-${id}`}
            />
          }
        />
      ))}
    </>
  );
}
