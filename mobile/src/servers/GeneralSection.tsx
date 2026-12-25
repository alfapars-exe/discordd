import { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import * as serverApi from '../../../client/src/api/servers';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { Server } from '../../../client/src/types';
import { showApiError } from '../../../client/src/utils/apiError';
import { Permissions } from '../../../client/src/utils/permissions';
import { AvatarCrop } from '../account/profile/AvatarCrop';
import { choosePicture } from '../account/profile/choosePicture';
import { Avatar } from '../ui/Avatar';
import { Button, Field, Heading, SwitchRow } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { space, themed } from '../ui/theme';
import { Notice, tell, usePermission } from './shared';

type Draft = { name: string; invite: boolean; community: boolean; afk: number };

const settingsOf = (server: Server): Draft => ({
  name: server.name,
  invite: server.invite_required,
  community: server.is_community === true,
  afk: server.afk_timeout_minutes ?? 60,
});

export function GeneralSection({ serverId }: { serverId: string }) {
  const { t } = useTranslation('settings');
  const allowed = usePermission(serverId, Permissions.Admin);
  const me = useAuthStore((s) => s.user?.id);
  const [server, setServer] = useState<Server | null>();
  const load = useCallback(async () => {
    setServer(undefined);
    setServer((await serverApi.getServer(serverId)).data ?? null);
  }, [serverId]);
  useEffect(() => {
    let current = true;
    void serverApi.getServer(serverId).then((res) => current && setServer(res.data ?? null));
    return () => {
      current = false;
    };
  }, [serverId]);

  if (!allowed) return <Notice text={t('noPermission')} />;
  if (server === undefined) return <Notice busy />;
  if (!server) return <Notice text={t('common:somethingWentWrong')} onRetry={load} />;
  const isOwner = server.owner_id === me;
  return (
    <>
      <Basics server={server} onSaved={setServer} />
      {!!server.livekit_instance_id && <LiveKit server={server} isOwner={isOwner} />}
      {isOwner && <DeleteServer server={server} />}
    </>
  );
}

function Basics({ server, onSaved }: { server: Server; onSaved: (server: Server) => void }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const [draft, setDraft] = useState<Partial<Draft>>({});
  const [busy, setBusy] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [cropping, setCropping] = useState<File>();
  const saved = settingsOf(server);
  const shown = { ...saved, ...draft };
  const changed = (Object.keys(saved) as (keyof Draft)[]).some((key) => shown[key] !== saved[key]);
  const change = (part: Partial<Draft>) => setDraft((now) => ({ ...now, ...part }));

  const save = async () => {
    setBusy(true);
    const res = await serverApi.updateServer(server.id, {
      name: shown.name,
      invite_required: shown.invite,
      is_community: shown.community,
      afk_timeout_minutes: shown.afk,
    });
    setBusy(false);
    if (!res.data) return showApiError(res, { fallbackKey: 'settings:serverSaveError' });
    onSaved(res.data);
    // What was changed while it was being saved stays.
    setDraft((now) =>
      Object.fromEntries(
        Object.entries(now).filter(([key, value]) => shown[key as keyof Draft] !== value),
      ),
    );
    tell(true, t('serverSaved'), '');
  };
  const upload = async (file: File) => {
    setCropping(undefined);
    setUploading(true);
    // A picture that is gone from the phone fails before anything is sent.
    const res = await serverApi
      .uploadServerIcon(server.id, file)
      .catch(() => ({ success: false, data: undefined }));
    setUploading(false);
    if (!res.data) return showApiError(res, { fallbackKey: 'settings:avatarUploadError' });
    onSaved(res.data);
    tell(true, t('serverSaved'), '');
  };
  const choose = async () => {
    const chosen = await choosePicture('avatarUploadError');
    // Cutting would leave one still picture of a GIF.
    if (chosen?.kind === 'gif') await upload(chosen.file);
    else setCropping(chosen?.file);
  };

  return (
    <>
      <View style={styles.icon}>
        <Avatar name={server.name} url={server.icon_url} size={80} square />
        <Button
          title={t('serverIcon')}
          kind="plain"
          busy={uploading}
          onPress={choose}
          testID="server-icon"
        />
      </View>
      {cropping && (
        <AvatarCrop
          square
          file={cropping}
          onClose={() => setCropping(undefined)}
          onDone={(file) => void upload(file)}
        />
      )}
      <View style={styles.form}>
        <Field
          label={t('serverName')}
          value={shown.name}
          onChangeText={(name) => change({ name })}
          maxLength={100}
          testID="server-name"
        />
      </View>
      <SwitchRow
        title={t('inviteRequired')}
        detail={t('inviteRequiredDesc')}
        value={shown.invite}
        onChange={(invite) => change({ invite })}
        testID="invite-required"
      />
      <SwitchRow
        title={t('serverCommunityClassification')}
        detail={t('serverCommunityClassificationHint')}
        value={shown.community}
        onChange={(community) => change({ community })}
        testID="community"
      />
      <SelectRow
        title={t('afkTimeout')}
        value={shown.afk}
        choices={[15, 30, 45, 60].map((value) => ({ value, title: t(`afkTimeout${value}`) }))}
        onChange={(afk) => change({ afk })}
        testID="afk"
      />
      <View style={styles.form}>
        <Text style={styles.hint}>{t(changed ? 'unsavedChanges' : 'afkTimeoutDesc')}</Text>
        <Button
          title={t('saveChanges')}
          busy={busy}
          disabled={!changed || !shown.name.trim()}
          onPress={save}
          testID="save-server"
        />
      </View>
    </>
  );
}

type LiveKitInfo = NonNullable<Awaited<ReturnType<typeof serverApi.getLiveKitSettings>>['data']>;

function LiveKit({ server, isOwner }: { server: Server; isOwner: boolean }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const [info, setInfo] = useState<LiveKitInfo | null>();
  const [url, setUrl] = useState<string>();
  const [key, setKey] = useState('');
  const [secret, setSecret] = useState('');
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let current = true;
    void serverApi
      .getLiveKitSettings(server.id)
      .then((res) => current && setInfo(res.data ?? null));
    return () => {
      current = false;
    };
  }, [server.id]);

  const save = async () => {
    const address = (url ?? info?.url ?? '').trim();
    setBusy(true);
    const res = await serverApi.updateServer(server.id, {
      livekit_url: address,
      livekit_key: key.trim(),
      livekit_secret: secret.trim(),
    });
    setBusy(false);
    if (!res.success) return showApiError(res, { fallbackKey: 'settings:livekitSaveError' });
    setInfo((now) => now && { ...now, url: address });
    setUrl(undefined);
    setKey('');
    setSecret('');
    tell(true, t('livekitSaved'), '');
  };

  if (info === undefined) return <Notice busy />;
  const editable = info && !info.is_platform_managed && isOwner;
  return (
    <>
      <Heading>{t('livekitSettings')}</Heading>
      <View style={styles.form}>
        {!info && <Text style={styles.hint}>{t('livekitNoInstance')}</Text>}
        {info?.is_platform_managed && (
          <Text style={styles.hint}>{t('livekitPlatformManaged')}</Text>
        )}
        {info && !info.is_platform_managed && !isOwner && (
          <Text style={styles.hint}>
            {t('livekitCurrentUrl')}: {info.url}
          </Text>
        )}
        {editable && (
          <>
            <Text style={styles.hint}>{t('livekitSettingsDesc')}</Text>
            <Field
              label={t('livekitUrl')}
              placeholder={t('livekitUrlPlaceholder')}
              autoCapitalize="none"
              autoCorrect={false}
              value={url ?? info.url}
              onChangeText={setUrl}
              testID="livekit-url"
            />
            <Field
              label={t('livekitApiKey')}
              placeholder={t('livekitApiKeyPlaceholder')}
              autoCapitalize="none"
              autoCorrect={false}
              value={key}
              onChangeText={setKey}
              testID="livekit-key"
            />
            <Field
              label={t('livekitApiSecret')}
              placeholder={t('livekitApiSecretPlaceholder')}
              secureTextEntry
              value={secret}
              onChangeText={setSecret}
              testID="livekit-secret"
            />
            <Button
              title={t('saveChanges')}
              busy={busy}
              disabled={!(url ?? info.url).trim() || !key.trim() || !secret.trim()}
              onPress={save}
              testID="save-livekit"
            />
          </>
        )}
      </View>
    </>
  );
}

function DeleteServer({ server }: { server: Server }) {
  const styles = useStyles();
  const { t } = useTranslation(['servers', 'settings']);
  const [typed, setTyped] = useState('');
  const [busy, setBusy] = useState(false);
  const remove = async () => {
    setBusy(true);
    const ok = await useServerStore.getState().deleteServer(server.id);
    setBusy(false);
    tell(ok, t('serverDeleted'), t('common:somethingWentWrong'));
  };
  return (
    <>
      <Heading>{t('settings:dangerZone')}</Heading>
      <View style={styles.form}>
        <Text style={styles.hint}>{t('deleteServerWarning')}</Text>
        <Field
          label={t('deleteServerConfirmLabel', { name: server.name }).replace(/<\/?strong>/g, '')}
          placeholder={t('deleteServerConfirmPlaceholder')}
          autoCapitalize="none"
          autoCorrect={false}
          value={typed}
          onChangeText={setTyped}
          testID="delete-server-name"
        />
        <Button
          title={t('deleteServer')}
          kind="danger"
          busy={busy}
          disabled={typed !== server.name}
          onPress={remove}
          testID="delete-server"
        />
      </View>
    </>
  );
}

const useStyles = themed((theme) => ({
  icon: { alignItems: 'center', gap: space[3], padding: space[4] },
  form: { padding: space[4], gap: space[3] },
  hint: { color: theme.muted },
}));
