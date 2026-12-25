import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  invokeApplicationTest,
  removeApplication,
  requestApplicationTransfer,
  revokeApplicationCredentials,
  saveApplicationManifest,
  type ApplicationAction,
  type ApplicationIdentity,
  type ApplicationManifest,
} from '../../../client/src/api/applications';
import { registerGameApplication } from '../../../client/src/api/gameApplications';
import { mfaErrorKey } from '../../../client/src/components/settings/mfaErrorKey';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { Button, Field, IconButton, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Form, Note } from './parts';
import type { useRequests } from './requests';

type ApplicationProps = {
  app: ApplicationIdentity;
  manifest?: ApplicationManifest;
  open: boolean;
  onToggle: () => void;
  onChanged: (app: ApplicationIdentity) => void;
  onManifest: (manifest: ApplicationManifest) => void;
  onRemoved: () => void;
  /** Something typed here would be lost by leaving. */
  onDraft: (unsaved: boolean) => void;
  reload: () => Promise<void>;
  requests: ReturnType<typeof useRequests>;
};

/** One own bot; its settings open below it. */
export function Application(props: ApplicationProps) {
  const { app, open, onToggle, onChanged, requests } = props;
  const { busy, setNotice, isCurrent, run } = requests;
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const [part, setPart] = useState<'manifest' | 'transfer' | 'remove'>();
  const name = app.display_name || app.username;

  const revoke = async () => {
    const sure = await confirm({
      title: t('applications.revoke'),
      message: t('applications.revokeConfirm', { name }),
      confirmLabel: t('applications.revoke'),
      danger: true,
    });
    if (!sure) return;
    await run(t('applications.revokeError'), async () => {
      const res = await revokeApplicationCredentials(app.id, isCurrent);
      if (!isCurrent()) return;
      if (!res.success) throw new Error(res.error);
      setNotice(t('applications.revoked'));
    });
  };

  const register = async () => {
    const sure = await confirm({
      title: t('linkedGames.register'),
      message: t('linkedGames.registerConfirm', { name }),
      confirmLabel: t('linkedGames.register'),
    });
    if (!sure) return;
    await run(t('linkedGames.saveError'), async () => {
      const res = await registerGameApplication(app.id, isCurrent);
      if (!isCurrent()) return;
      if (res.data?.application_id !== app.id) throw new Error('not registered');
      onChanged({ ...app, is_game_application: true });
    });
  };

  const partButton = (id: 'manifest' | 'transfer' | 'remove', title: string) => (
    <Button
      title={t(title)}
      kind={id === 'remove' ? 'danger' : 'plain'}
      disabled={busy}
      onPress={() => setPart(part === id ? undefined : id)}
      testID={`app-${id}`}
    />
  );

  return (
    <>
      <Row
        title={name}
        detail={`@${app.username} · ${app.id}`}
        end={<Icon name={open ? 'close' : 'forward'} />}
        onPress={onToggle}
        testID={`app-${app.id}`}
      />
      {open && (
        <>
          {app.is_game_application && <Note>{t('linkedGames.registered')}</Note>}
          <Form>
            {partButton('manifest', 'applications.configure')}
            {part === 'manifest' && <Manifest {...props} onDone={() => setPart(undefined)} />}
            {!app.is_game_application && (
              <Button
                title={t('linkedGames.register')}
                kind="plain"
                disabled={busy}
                onPress={() => void register()}
                testID="app-register-game"
              />
            )}
            <Button
              title={t('applications.revoke')}
              kind="plain"
              disabled={busy}
              onPress={() => void revoke()}
              testID="app-revoke"
            />
            {partButton('transfer', 'applications.transfer')}
            {part === 'transfer' && <Transfer {...props} onDone={() => setPart(undefined)} />}
            {partButton('remove', 'applications.remove')}
            {part === 'remove' && <Remove {...props} name={name} />}
          </Form>
        </>
      )}
    </>
  );
}

function useDraft(unsaved: boolean, onDraft: (unsaved: boolean) => void) {
  useEffect(() => {
    onDraft(unsaved);
    return () => onDraft(false);
  }, [onDraft, unsaved]);
}

type PartProps = ApplicationProps & { onDone: () => void };

function Manifest({ app, manifest, onManifest, onDone, onDraft, requests }: PartProps) {
  const { busy, setNotice, isCurrent, run } = requests;
  const { t } = useTranslation('settings');
  const [description, setDescription] = useState(manifest?.description ?? '');
  const [testMode, setTestMode] = useState(manifest?.test_mode ?? false);
  const [actions, setActions] = useState<ApplicationAction[]>(manifest?.actions ?? []);
  const [name, setName] = useState('');
  const [label, setLabel] = useState('');
  const saved = manifest?.actions ?? [];
  const changed =
    description !== (manifest?.description ?? '') ||
    testMode !== (manifest?.test_mode ?? false) ||
    actions.map((action) => action.name + action.label).join() !==
      saved.map((action) => action.name + action.label).join();
  useDraft(changed || !!name || !!label, onDraft);

  const add = () => {
    setActions([...actions, { name, label: label.trim(), context: 'message' }]);
    setName('');
    setLabel('');
  };
  const save = () =>
    run(t('applications.manifestSaveError'), async () => {
      const sent = actions.map((action) => ({
        name: action.name,
        label: action.label,
        context: 'message' as const,
      }));
      const { data } = await saveApplicationManifest(
        app.id,
        description,
        testMode,
        sent,
        isCurrent,
      );
      if (!isCurrent()) return;
      if (!data) throw new Error('not saved');
      setNotice(t('applications.manifestSaved'));
      onManifest(data);
      onDone();
    });
  const test = (actionId: string) =>
    run(t('applications.testError'), async () => {
      const res = await invokeApplicationTest(app.id, actionId, isCurrent);
      if (!isCurrent()) return;
      if (!res.success) throw new Error(res.error);
      setNotice(t('applications.testQueued'));
    });

  return (
    <>
      <Field
        label={t('applications.manifestDescription')}
        value={description}
        onChangeText={setDescription}
        maxLength={500}
        multiline
        editable={!busy}
        testID="app-description"
      />
      <SwitchRow
        title={t('applications.testMode')}
        value={testMode}
        disabled={busy}
        onChange={setTestMode}
        testID="app-test-mode"
      />
      <Note>{t('applications.messageActions')}</Note>
      {actions.map((action, index) => (
        <Row
          key={`${action.name}-${index}`}
          title={action.label}
          detail={action.name}
          end={
            <>
              {/* Only a saved action in saved test mode exists for the server. */}
              {manifest?.test_mode && testMode && action.id && (
                <IconButton
                  icon="send"
                  label={t('applications.testAction')}
                  disabled={busy}
                  onPress={() => void test(action.id!)}
                  testID={`app-test-${action.name}`}
                />
              )}
              <IconButton
                icon="trash"
                label={t('applications.removeAction')}
                disabled={busy}
                onPress={() => setActions(actions.filter((other) => other !== action))}
                testID={`app-drop-${action.name}`}
              />
            </>
          }
        />
      ))}
      <Field
        label={t('applications.actionName')}
        value={name}
        onChangeText={(text) => setName(text.toLowerCase())}
        maxLength={32}
        autoCapitalize="none"
        autoCorrect={false}
        editable={!busy}
        testID="app-action-name"
      />
      <Field
        label={t('applications.actionLabel')}
        value={label}
        onChangeText={setLabel}
        maxLength={64}
        editable={!busy}
        testID="app-action-label"
      />
      <Button
        title={t('applications.addAction')}
        kind="plain"
        disabled={busy || !/^[a-z0-9_]{1,32}$/.test(name) || !label.trim() || actions.length >= 10}
        onPress={add}
        testID="app-action-add"
      />
      <Button
        title={t('applications.saveManifest')}
        disabled={busy}
        onPress={() => void save()}
        testID="app-manifest-save"
      />
    </>
  );
}

function Transfer({ app, onDone, onDraft, requests }: PartProps) {
  const { busy, setNotice, isCurrent, run } = requests;
  const { t } = useTranslation('settings');
  const [recipient, setRecipient] = useState('');
  useDraft(!!recipient, onDraft);
  const send = () =>
    run(t('applications.transferError'), async () => {
      const res = await requestApplicationTransfer(app.id, recipient.trim(), isCurrent);
      if (!isCurrent()) return;
      if (!res.success) throw new Error(res.error);
      setNotice(t('applications.transferRequested'));
      onDone();
    });
  return (
    <>
      <Field
        label={t('applications.recipient')}
        value={recipient}
        onChangeText={setRecipient}
        autoCapitalize="none"
        autoCorrect={false}
        editable={!busy}
        testID="app-recipient"
      />
      <Button
        title={t('applications.requestTransfer')}
        disabled={busy || !recipient.trim()}
        onPress={() => void send()}
        testID="app-transfer-send"
      />
    </>
  );
}

function Remove({
  app,
  name,
  onRemoved,
  onDraft,
  reload,
  requests,
}: ApplicationProps & { name: string }) {
  const { busy, setProblem, setNotice, isCurrent, run } = requests;
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const ownerId = useAuthStore((s) => s.user?.id);
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [typed, setTyped] = useState('');
  const [consent, setConsent] = useState(false);
  useDraft(!!password || !!code || !!typed || consent, onDraft);

  const remove = async () => {
    const sure = await confirm({
      title: t('applications.remove'),
      message: t('applications.removeConfirm', { name }),
      confirmLabel: t('applications.remove'),
      danger: true,
    });
    if (!sure || !ownerId) return;
    await run(t('applications.removeError'), async () => {
      const res = await removeApplication(ownerId, app.id, password, code, typed, isCurrent);
      if (!isCurrent()) return;
      if (res.data?.removed === true) {
        setNotice(t('applications.removed'));
        onRemoved();
        return;
      }
      await reload().catch(() => {});
      const owns =
        res.code === 'APPLICATION_OWNS_SERVERS' || res.code === 'APPLICATION_OWNS_APPLICATIONS';
      setProblem(
        t(
          mfaErrorKey(res.code) ??
            (owns ? 'applications.handoffRequired' : 'applications.removeError'),
        ),
      );
    });
  };

  return (
    <>
      <Note>{t('applications.retention')}</Note>
      <Field
        label={t('currentPassword')}
        value={password}
        onChangeText={setPassword}
        secureTextEntry
        autoComplete="current-password"
        editable={!busy}
        testID="app-remove-password"
      />
      <Field
        label={t('mfa.code')}
        value={code}
        onChangeText={setCode}
        maxLength={64}
        autoCapitalize="none"
        autoComplete="one-time-code"
        editable={!busy}
        testID="app-remove-code"
      />
      <Field
        label={t('applications.typeRemove')}
        value={typed}
        onChangeText={setTyped}
        autoCapitalize="characters"
        autoCorrect={false}
        editable={!busy}
        testID="app-remove-text"
      />
      <SwitchRow
        title={t('applications.confirmRemove')}
        detail={t('applications.consent')}
        value={consent}
        disabled={busy}
        onChange={setConsent}
        testID="app-remove-consent"
      />
      <Button
        title={t('applications.confirmRemove')}
        kind="danger"
        disabled={busy || !password || typed !== 'REMOVE' || !consent}
        onPress={() => void remove()}
        testID="app-remove-now"
      />
    </>
  );
}
