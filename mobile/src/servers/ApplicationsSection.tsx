import { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  installServerApplication,
  listServerApplications,
  revokeServerApplication,
  SERVER_APPLICATIONS_CHANGED_EVENT,
  type ApplicationInstallation,
} from '../../../client/src/api/applications';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { Button, Field, Heading, IconButton, Row, SwitchRow } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { Notice, tell } from './shared';

/** The messages offer what the installed programs can do. */
const tellMessages = (serverID: string) =>
  window.dispatchEvent(
    new CustomEvent(SERVER_APPLICATIONS_CHANGED_EVENT, { detail: { serverID } }),
  );

/** The programs that may read or answer in this server. */
export function ApplicationsSection({ serverId }: { serverId: string }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const [items, setItems] = useState<ApplicationInstallation[]>();
  const [failed, setFailed] = useState(false);
  const [id, setId] = useState('');
  const [read, setRead] = useState(false);
  const [respond, setRespond] = useState(true);
  const [busy, setBusy] = useState(false);

  const load = useCallback(async () => {
    setFailed(false);
    const res = await listServerApplications(serverId);
    if (res.data) setItems(res.data.applications ?? []);
    else setFailed(true);
  }, [serverId]);
  useEffect(() => void load(), [load]);

  const install = async () => {
    setBusy(true);
    const scopes = [...(read ? ['read_message'] : []), ...(respond ? ['send_response'] : [])];
    const res = await installServerApplication(serverId, id.trim(), scopes);
    setBusy(false);
    tell(res.success, t('serverApplications.installed'), t('serverApplications.installError'));
    if (!res.success) return;
    setId('');
    tellMessages(serverId);
    void load();
  };
  const revoke = async ({ application_id, application_name }: ApplicationInstallation) => {
    const title = t('serverApplications.revoke');
    const message = t('serverApplications.revokeConfirm', { name: application_name });
    if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return;
    const res = await revokeServerApplication(serverId, application_id);
    tell(res.success, t('serverApplications.revoked'), t('serverApplications.revokeError'));
    if (!res.success) return;
    tellMessages(serverId);
    void load();
  };
  const scopeNames: Record<string, string> = {
    read_message: t('serverApplications.readMessage'),
    send_response: t('serverApplications.sendResponse'),
  };
  return (
    <>
      <View style={styles.form}>
        <Text style={styles.hint}>{t('serverApplications.description')}</Text>
        <Field
          label={t('serverApplications.applicationID')}
          value={id}
          onChangeText={setId}
          autoCapitalize="none"
          autoCorrect={false}
          testID="application-id"
        />
      </View>
      <SwitchRow
        title={t('serverApplications.readMessage')}
        value={read}
        onChange={setRead}
        testID="application-read"
      />
      <SwitchRow
        title={t('serverApplications.sendResponse')}
        value={respond}
        onChange={setRespond}
        testID="application-respond"
      />
      <View style={styles.form}>
        <Button
          title={t('serverApplications.install')}
          busy={busy}
          disabled={!id.trim() || (!read && !respond)}
          onPress={install}
          testID="install-application"
        />
      </View>
      {!!items?.length && <Heading>{t('serverApplications.title')}</Heading>}
      {items?.map((item) => (
        <View key={item.application_id} style={styles.line}>
          <View style={styles.grow}>
            <Row
              title={item.application_name}
              detail={
                item.revoked_at
                  ? t('serverApplications.revokedState')
                  : item.scopes.map((scope) => scopeNames[scope] ?? scope).join(', ')
              }
              disabled={!!item.revoked_at}
            />
          </View>
          {!item.revoked_at && (
            <IconButton
              icon="trash"
              label={`${t('serverApplications.revoke')}, ${item.application_name}`}
              onPress={() => void revoke(item)}
              testID={`revoke-${item.application_id}`}
            />
          )}
        </View>
      ))}
      {!items &&
        (failed ? (
          <Notice text={t('serverApplications.loadError')} onRetry={load} />
        ) : (
          <Notice busy />
        ))}
    </>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  hint: { color: theme.muted },
  line: { flexDirection: 'row', alignItems: 'center' },
  grow: { flex: 1 },
}));
