import { Fragment, useEffect, useState } from 'react';
import { Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  createApplication,
  listApplicationManifests,
  listApplications,
  listIncomingApplicationTransfers,
  resolveApplicationTransfer,
  type ApplicationIdentity,
  type ApplicationManifest,
  type ApplicationTransferRequest,
} from '../../../client/src/api/applications';
import { copyToClipboard } from '../../../client/src/utils/constants';
import { Button, Field, Heading, Row } from '../ui/controls';
import { themed } from '../ui/theme';
import { Application } from './Application';
import { Form, Note } from './parts';
import { useRequests, useUnsaved } from './requests';

/** The bots a person owns, and those someone wants to hand over to them. */
export function Applications() {
  const { t } = useTranslation('settings');
  const requests = useRequests();
  const { busy, problem, setProblem, notice, setNotice, isCurrent, run } = requests;
  const [owned, setOwned] = useState<ApplicationIdentity[]>();
  const [manifests, setManifests] = useState<ApplicationManifest[]>([]);
  const [incoming, setIncoming] = useState<ApplicationTransferRequest[]>();
  const [openId, setOpenId] = useState<string>();
  const [username, setUsername] = useState('');
  const [name, setName] = useState('');
  const [token, setToken] = useState('');
  const [draft, setDraft] = useState(false);
  useUnsaved(!!token || !!username || !!name || draft);

  const load = async () => {
    const [bots, transfers, actions] = await Promise.all([
      listApplications(isCurrent),
      listIncomingApplicationTransfers(isCurrent),
      listApplicationManifests(isCurrent),
    ]);
    if (!isCurrent()) return;
    if (!bots.data || !transfers.data || !actions.data) throw new Error('incomplete');
    setOwned(bots.data.bots ?? []);
    setIncoming(transfers.data.requests ?? []);
    setManifests(actions.data.applications ?? []);
  };
  const refresh = () => run(t('applications.loadError'), load);
  useEffect(() => {
    void refresh();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const create = () =>
    run(t('applications.createError'), async () => {
      const { data } = await createApplication(username.trim(), name.trim(), isCurrent);
      if (!isCurrent()) return;
      if (!data?.bot || !data.token) throw new Error('not created');
      setOwned((all = []) => [...all, data.bot]);
      setToken(data.token);
      setUsername('');
      setName('');
    });

  const resolve = (request: ApplicationTransferRequest, accept: boolean) =>
    run(t('applications.transferResolveError'), async () => {
      const { data } = await resolveApplicationTransfer(request.id, accept, isCurrent);
      if (!isCurrent()) return;
      if (data?.accepted !== accept || (accept && !data.token)) throw new Error('not resolved');
      setIncoming((all) => all?.filter(({ id }) => id !== request.id));
      setNotice(t(accept ? 'applications.transferAccepted' : 'applications.transferDeclined'));
      if (accept) {
        setToken(data.token!);
        await load().catch(() => {
          if (isCurrent()) setProblem(t('applications.loadError'));
        });
      }
    });

  return (
    <>
      <Note>{t('applications.description')}</Note>
      {!!problem && (
        <Note problem testID="apps-problem">
          {problem}
        </Note>
      )}
      {!!notice && <Note testID="apps-notice">{notice}</Note>}

      <Heading>{t('applications.create')}</Heading>
      <Form>
        <Field
          label={t('applications.username')}
          value={username}
          onChangeText={setUsername}
          maxLength={32}
          autoCapitalize="none"
          autoCorrect={false}
          editable={!busy}
          testID="app-username"
        />
        <Field
          label={t('applications.displayName')}
          value={name}
          onChangeText={setName}
          maxLength={32}
          editable={!busy}
          testID="app-name"
        />
        <Button
          title={t('applications.create')}
          disabled={busy || !!token || username.trim().length < 3 || !name.trim()}
          onPress={() => void create()}
          testID="app-create"
        />
      </Form>
      {!!token && <Token token={token} onSaved={() => setToken('')} />}
      <Heading>{t('applications.incoming')}</Heading>
      {incoming?.length === 0 && <Note>{t('applications.noIncoming')}</Note>}
      {incoming?.map((request) => (
        <Fragment key={request.id}>
          <Row
            title={request.application_name}
            detail={`@${request.application_username} · ${t('applications.from', {
              name: request.from_name,
            })}`}
          />
          <Form>
            <Button
              title={t('applications.acceptTransfer')}
              // The new token would replace one that is still waiting to be saved.
              disabled={busy || !!token}
              onPress={() => void resolve(request, true)}
              testID={`transfer-accept-${request.id}`}
            />
            <Button
              title={t('applications.declineTransfer')}
              kind="plain"
              disabled={busy}
              onPress={() => void resolve(request, false)}
              testID={`transfer-decline-${request.id}`}
            />
          </Form>
        </Fragment>
      ))}

      <Heading>{t('applications.owned')}</Heading>
      {owned?.length === 0 && <Note>{t('applications.empty')}</Note>}
      {owned?.map((app) => (
        <Application
          key={app.id}
          app={app}
          manifest={manifests.find((m) => m.application_id === app.id)}
          open={openId === app.id}
          onToggle={() => setOpenId(openId === app.id ? undefined : app.id)}
          onChanged={(changed) =>
            setOwned((all) => all?.map((other) => (other.id === app.id ? changed : other)))
          }
          onManifest={(saved) =>
            setManifests((all) => [...all.filter((m) => m.application_id !== app.id), saved])
          }
          onRemoved={() => setOwned((all) => all?.filter(({ id }) => id !== app.id))}
          onDraft={setDraft}
          reload={load}
          requests={requests}
        />
      ))}

      <Form>
        <Button
          title={t('applications.refresh')}
          kind="plain"
          busy={busy}
          onPress={() => void refresh()}
          testID="apps-refresh"
        />
      </Form>
    </>
  );
}

/** Shown this once; the server keeps no readable copy. */
function Token({ token, onSaved }: { token: string; onSaved: () => void }) {
  const { t } = useTranslation(['settings', 'common']);
  const styles = useStyles();
  const [copied, setCopied] = useState<boolean>();
  const copy = () =>
    copyToClipboard(token).then(
      () => setCopied(true),
      () => setCopied(false),
    );
  return (
    <>
      <Heading>{t('applications.token')}</Heading>
      <Note>{t('applications.tokenWarning')}</Note>
      <Form>
        <Text selectable style={styles.token} testID="app-token">
          {token}
        </Text>
        <Button title={t('applications.copyToken')} onPress={copy} testID="app-token-copy" />
        <Button
          title={t('applications.tokenSaved')}
          kind="plain"
          onPress={onSaved}
          testID="app-token-saved"
        />
      </Form>
      {copied !== undefined && (
        <Note problem={!copied}>
          {t(copied ? 'common:copySuccess' : 'common:shortcutCopyFailed')}
        </Note>
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  token: { color: theme.title, fontFamily: 'monospace', fontSize: 14 },
}));
