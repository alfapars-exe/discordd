import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { Button, Field, Heading, SwitchRow } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { useChoices } from './choices';
import { Form, Note, Related, SyncStatus } from './parts';

type Overrides = Record<string, boolean>;
type ActivityChoices = {
  shareGameActivity: boolean;
  gameActivityNewServerAudience: 'none' | 'small' | 'all';
  gameActivityServerOverrides: Overrides;
  allowFriendsToJoinGame: boolean;
  allowVoiceParticipantsToJoinGame: boolean;
};
const limit = 1024;

export function ActivityPrivacy() {
  const { t } = useTranslation('settings');
  const ready = usePreferencesStore((s) => s.isLoaded && s.accountId === userId());
  const [chosen, change] = useChoices<ActivityChoices>('privacy');
  const off = !ready;
  return (
    <>
      <SyncStatus />
      <Note>{t('activityPrivacyDescription')}</Note>
      {off && <Note testID="activity-waiting">{t('activityPrivacyWaiting')}</Note>}
      <SwitchRow
        title={t('activityPrivacyMaster')}
        value={ready && chosen.shareGameActivity === true}
        disabled={off}
        onChange={(shareGameActivity) => change({ shareGameActivity })}
        testID="activity-share"
      />
      <Note>{t('activityPrivacyMasterHint')}</Note>
      <SelectRow
        title={t('activityPrivacyNewServer')}
        value={(ready && chosen.gameActivityNewServerAudience) || 'none'}
        choices={[
          { value: 'none', title: t('activityPrivacyAudienceNone') },
          { value: 'small', title: t('activityPrivacyAudienceSmall') },
          { value: 'all', title: t('activityPrivacyAudienceAll') },
        ]}
        disabled={off}
        onChange={(audience) => change({ gameActivityNewServerAudience: audience })}
        testID="activity-new-server"
      />
      <Note>{t('activityPrivacyNewServerHint')}</Note>
      <Note>{t('activityPrivacyLocalNotice')}</Note>
      <Note>{t('activityPrivacySelfReportedNotice')}</Note>

      <Heading>{t('gameJoinPrivacyTitle')}</Heading>
      <Note>{t('gameJoinPrivacyHint')}</Note>
      {(['allowFriendsToJoinGame', 'allowVoiceParticipantsToJoinGame'] as const).map((field) => (
        <SwitchRow
          key={field}
          title={t(field)}
          value={ready && chosen[field] === true}
          disabled={off}
          onChange={(value) => change({ [field]: value })}
          testID={`activity-${field}`}
        />
      ))}
      {ready && <Servers />}
      <Related section="registered-games" />
    </>
  );
}

const userId = () => useAuthStore.getState().user?.id;

function Servers() {
  const { t } = useTranslation('settings');
  const [chosen, change] = useChoices<ActivityChoices>('privacy');
  const servers = useServerStore((s) => s.servers);
  const [search, setSearch] = useState('');
  const [sort, setSort] = useState<'name' | 'sidebar'>('name');
  const [full, setFull] = useState(false);
  const stored: unknown = chosen.gameActivityServerOverrides ?? {};
  const invalid = !isOverrides(stored);
  const own = invalid ? {} : stored;

  const share = (ids: string[], allowed: boolean) => {
    const changed = Object.fromEntries(ids.map((id) => [id, allowed]));
    const tooMany = Object.keys({ ...own, ...changed }).length > limit;
    setFull(tooMany);
    if (!tooMany) change({ gameActivityServerOverrides: changed });
  };

  const needle = search.trim().toLocaleLowerCase();
  const shown = servers.filter(({ name }) => name.toLocaleLowerCase().includes(needle));
  if (sort === 'name') {
    shown.sort((a, b) => a.name.localeCompare(b.name) || a.id.localeCompare(b.id));
  }
  return (
    <>
      <Heading>{t('activityPrivacyServers')}</Heading>
      <Note>{t('activityPrivacyServerHint')}</Note>
      <Form>
        <Field
          label={t('activityPrivacySearch')}
          value={search}
          onChangeText={setSearch}
          testID="activity-search"
        />
      </Form>
      <SelectRow
        title={t('activityPrivacySort')}
        value={sort}
        choices={[
          { value: 'name', title: t('activityPrivacySortName') },
          { value: 'sidebar', title: t('activityPrivacySortSidebar') },
        ]}
        onChange={setSort}
        testID="activity-sort"
      />
      <Form>
        <Button
          title={t('activityPrivacyEnableCurrent')}
          kind="plain"
          disabled={invalid || servers.length === 0}
          onPress={() =>
            share(
              servers.map(({ id }) => id),
              true,
            )
          }
          testID="activity-enable-all"
        />
      </Form>
      {invalid && <Note problem>{t('activityPrivacyInvalidOverrides')}</Note>}
      {full && <Note problem>{t('activityPrivacyLimit', { limit })}</Note>}
      {shown.length === 0 && (
        <Note>{t(servers.length ? 'activityPrivacyNoResults' : 'activityPrivacyNoServers')}</Note>
      )}
      {shown.map(({ id, name, game_activity_audience }) => (
        <SwitchRow
          key={id}
          title={name}
          value={own[id] ?? game_activity_audience === true}
          disabled={invalid}
          onChange={(allowed) => share([id], allowed)}
          testID={`activity-server-${id}`}
        />
      ))}
    </>
  );
}

function isOverrides(value: unknown): value is Overrides {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const entries = Object.entries(value);
  return (
    entries.length <= limit &&
    entries.every(([id, allowed]) => id && id.length <= 256 && typeof allowed === 'boolean')
  );
}
