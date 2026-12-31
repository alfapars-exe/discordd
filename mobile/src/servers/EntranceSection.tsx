import { useCallback, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import * as entranceApi from '../../../client/src/api/entrance';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useMemberStore } from '../../../client/src/stores/memberStore';
import type { ServerEntranceSettings } from '../../../client/src/types/entrance';
import { Permissions } from '../../../client/src/utils/permissions';
import { Button, Heading, Row, SwitchRow } from '../ui/controls';
import { Slider } from '../ui/inputs';
import { Notice, tell, usePermission } from './shared';

export function EntranceSection({ serverId }: { serverId: string }) {
  const canManage = usePermission(serverId, Permissions.ManageSoundboard);
  const canMute = usePermission(serverId, Permissions.MuteMembers);
  return (
    <>
      {canManage && <Limits serverId={serverId} />}
      {canMute && <Muted serverId={serverId} />}
    </>
  );
}

function Limits({ serverId }: { serverId: string }) {
  const { t } = useTranslation('entrance');
  const [settings, setSettings] = useState<ServerEntranceSettings>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const groups = useChannelStore((s) => s.categories);
  const voice = groups.flatMap((group) => group.channels).filter((c) => c.type === 'voice');

  const load = useCallback(async () => {
    setError(undefined);
    const res = await entranceApi.getServerSettings(serverId);
    if (res.data) setSettings(res.data);
    else setError(t(entranceApi.entranceErrorKey(res)));
  }, [serverId, t]);
  useEffect(() => void load(), [load]);

  if (!settings) return error ? <Notice text={error} onRetry={load} /> : <Notice busy />;
  const off = settings.disabled_channel_ids ?? [];
  const patch = async (change: entranceApi.ServerEntranceSettingsPatch) => {
    setBusy(true);
    const res = await entranceApi.patchServerSettings(serverId, change);
    setBusy(false);
    if (res.data) setSettings({ ...res.data, disabled_channel_ids: off });
    else tell(false, '', t(entranceApi.entranceErrorKey(res)));
  };
  const allow = async (id: string, enabled: boolean) => {
    setBusy(true);
    const res = await entranceApi.setChannelEnabled(serverId, id, enabled);
    setBusy(false);
    if (!res.success) return tell(false, '', t(entranceApi.entranceErrorKey(res)));
    const rest = off.filter((one) => one !== id);
    setSettings({ ...settings, disabled_channel_ids: enabled ? rest : [...rest, id] });
  };
  return (
    <>
      <SwitchRow
        title={t('serverEnabled')}
        value={settings.enabled}
        disabled={busy}
        onChange={(enabled) => void patch({ enabled })}
        testID="entrance-enabled"
      />
      <Slider
        title={t('maxDuration')}
        value={settings.max_duration_ms}
        min={500}
        max={5000}
        step={100}
        show={(value) => t('seconds', { value: (value / 1000).toFixed(1) })}
        disabled={busy}
        onDone={(max_duration_ms) => void patch({ max_duration_ms })}
        testID="entrance-length"
      />
      <Heading>{t('channelsTitle')}</Heading>
      {voice.map((channel) => (
        <SwitchRow
          key={channel.id}
          title={t('channelEnabled', { channel: channel.name })}
          value={!off.includes(channel.id)}
          disabled={busy}
          onChange={(enabled) => void allow(channel.id, enabled)}
          testID={`entrance-${channel.name}`}
        />
      ))}
      {!voice.length && <Notice text={t('noVoiceChannels')} />}
    </>
  );
}

function Muted({ serverId }: { serverId: string }) {
  const { t } = useTranslation('entrance');
  const members = useMemberStore((s) => s.membersByServer[serverId]);
  const [ids, setIds] = useState<string[]>();
  const [error, setError] = useState<string>();
  const load = useCallback(async () => {
    setError(undefined);
    const res = await entranceApi.listMutes(serverId);
    if (res.data) setIds(res.data.user_ids);
    else setError(t(entranceApi.entranceErrorKey(res)));
  }, [serverId, t]);
  useEffect(() => void load(), [load]);

  const nameOf = (id: string) => {
    const member = members?.find((one) => one.id === id);
    return member?.nickname || member?.display_name || member?.username || t('unknownMember');
  };
  const unmute = async (id: string) => {
    const res = await entranceApi.unmuteMember(serverId, id);
    if (res.success) setIds((now) => now?.filter((one) => one !== id));
    else tell(false, '', t(entranceApi.entranceErrorKey(res)));
  };
  return (
    <>
      <Heading>{t('mutedTitle')}</Heading>
      {!ids && (error ? <Notice text={error} onRetry={load} /> : <Notice busy />)}
      {ids && !ids.length && <Notice text={t('noMuted')} />}
      {ids?.map((id) => (
        <Row
          key={id}
          title={nameOf(id)}
          end={
            <Button
              title={t('unmute')}
              kind="plain"
              onPress={() => void unmute(id)}
              testID={`unmute-${id}`}
            />
          }
        />
      ))}
    </>
  );
}
