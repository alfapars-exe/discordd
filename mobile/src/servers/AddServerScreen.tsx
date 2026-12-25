import { useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { showApiError } from '../../../client/src/utils/apiError';
import { ALLOW_SERVER_CREATION } from '../../../client/src/utils/constants';
import { Button, Field, Heading } from '../ui/controls';
import { Segments } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { tell, useTitle } from './shared';

export function openServer(id: string) {
  useServerStore.getState().setActiveServer(id);
  useUIStore.getState().openServer(id);
}

/** Joining a server by its invite, and making one where that is switched on. */
export function AddServerScreen() {
  const styles = useStyles();
  const { t } = useTranslation('servers');
  const [code, setCode] = useState('');
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  useTitle(t(ALLOW_SERVER_CREATION ? 'addServer' : 'joinServer'));

  const join = async () => {
    setBusy(true);
    // The whole link is fine as well.
    const last = code.trim().split('/').filter(Boolean).at(-1) ?? '';
    const server = await useServerStore.getState().joinServer(last);
    setBusy(false);
    setFailed(!server);
    if (!server) return;
    tell(true, t('serverJoined'), '');
    openServer(server.id);
  };
  return (
    <Page>
      <View style={styles.form}>
        <Field
          label={t('inviteCode')}
          placeholder={t('inviteCodePlaceholder')}
          autoCapitalize="none"
          autoCorrect={false}
          value={code}
          onChangeText={(text) => {
            setCode(text);
            setFailed(false);
          }}
          error={failed ? t('invalidInviteCode') : null}
          testID="invite-code"
        />
        <Button
          title={t('joinButton')}
          busy={busy}
          disabled={!code.trim()}
          onPress={join}
          testID="join"
        />
      </View>
      {ALLOW_SERVER_CREATION && <CreateServer />}
    </Page>
  );
}

type Host = 'mqvi_hosted' | 'self_hosted';

function CreateServer() {
  const styles = useStyles();
  const { t } = useTranslation('servers');
  const [name, setName] = useState('');
  const [host, setHost] = useState<Host>('mqvi_hosted');
  const [url, setUrl] = useState('');
  const [key, setKey] = useState('');
  const [secret, setSecret] = useState('');
  const [busy, setBusy] = useState(false);
  const own = host === 'self_hosted';
  const complete = name.trim() && (!own || (url.trim() && key.trim() && secret.trim()));

  const create = async () => {
    setBusy(true);
    const res = await useServerStore.getState().createServer({
      name: name.trim(),
      host_type: host,
      ...(own && {
        livekit_url: url.trim(),
        livekit_key: key.trim(),
        livekit_secret: secret.trim(),
      }),
    });
    setBusy(false);
    if (!res.success || !res.data) {
      showApiError(res, { fallbackKey: 'common:somethingWentWrong' });
      return;
    }
    tell(true, t('serverCreated'), '');
    openServer(res.data.id);
  };
  return (
    <>
      <Heading>{t('createServer')}</Heading>
      <Segments<Host>
        value={host}
        onChange={setHost}
        testID="host"
        choices={[
          { value: 'mqvi_hosted', title: t('mqviHosted') },
          { value: 'self_hosted', title: t('selfHosted') },
        ]}
      />
      <View style={styles.form}>
        <Field
          label={t('serverName')}
          placeholder={t('serverNamePlaceholder')}
          value={name}
          onChangeText={setName}
          maxLength={100}
          testID="create-name"
        />
        {own && (
          <>
            <Field
              label={t('livekitUrl')}
              placeholder={t('livekitUrlPlaceholder')}
              autoCapitalize="none"
              value={url}
              onChangeText={setUrl}
              testID="create-url"
            />
            <Field
              label={t('livekitKey')}
              autoCapitalize="none"
              value={key}
              onChangeText={setKey}
              testID="create-key"
            />
            <Field
              label={t('livekitSecret')}
              secureTextEntry
              value={secret}
              onChangeText={setSecret}
              testID="create-secret"
            />
          </>
        )}
        <Button
          title={t('createButton')}
          busy={busy}
          disabled={!complete}
          onPress={create}
          testID="create-server"
        />
      </View>
    </>
  );
}

const useStyles = themed(() => ({ form: { padding: space[4], gap: space[3] } }));
