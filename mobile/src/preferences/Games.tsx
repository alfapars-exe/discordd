import { Fragment, useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
  listGameApplicationGrants,
  revokeGameApplicationGrant,
  updateGameApplicationGrant,
  type GameApplicationGrant,
} from '../../../client/src/api/gameApplications';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { Button, Field, Heading, Row, SwitchRow } from '../ui/controls';
import { Form, Note, Related } from './parts';
import { useRequests, useUnsaved } from './requests';

/** Games are only detected on Windows; what remains here is which games may write to the person. */
export function Games() {
  const { t } = useTranslation(['settings', 'phone']);
  return (
    <>
      <Note>{t('phone:preferences.gamesOnComputer')}</Note>
      <LinkedGames />
      <Related section="activity-privacy" />
    </>
  );
}

function LinkedGames() {
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { busy, problem, setProblem, isCurrent, run } = useRequests();
  const [grants, setGrants] = useState<GameApplicationGrant[]>();
  const [newId, setNewId] = useState('');
  useUnsaved(!!newId.trim());

  const load = async () => {
    const res = await listGameApplicationGrants(isCurrent);
    if (!isCurrent()) return;
    if (!res.success || !res.data) throw new Error(res.error);
    setGrants(res.data.grants ?? []);
  };
  const refresh = () => run(t('linkedGames.loadError'), load);
  useEffect(() => {
    void refresh();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const ask = (action: 'authorize' | 'revoke', name: string) =>
    confirm({
      title: t(`linkedGames.${action}`),
      message: t(`linkedGames.${action}Confirm`, { name }),
      confirmLabel: t(`linkedGames.${action}`),
      danger: action === 'revoke',
    });

  /** `allowed` undefined takes the whole permission back. */
  const change = async (id: string, grant?: GameApplicationGrant, allowed?: boolean) => {
    const name = grant?.application_name || id;
    const asks = allowed === undefined ? 'revoke' : !grant || grant.revoked_at ? 'authorize' : null;
    if (asks && !(await ask(asks, name))) return;
    await run(t('linkedGames.saveError'), async () => {
      const revision = grant?.revision ?? 0;
      const res =
        allowed === undefined
          ? await revokeGameApplicationGrant(id, revision, isCurrent)
          : await updateGameApplicationGrant(id, revision, allowed, isCurrent);
      if (!isCurrent()) return;
      const saved = res.data;
      if (
        !res.success ||
        saved?.application_id !== id ||
        !(saved.revision > revision) ||
        !!saved.revoked_at !== (allowed === undefined) ||
        saved.messaging_enabled !== (allowed ?? false)
      ) {
        await load();
        setProblem(t(res.code === 'CONFLICT' ? 'linkedGames.conflict' : 'linkedGames.saveError'));
        return;
      }
      setGrants((all = []) => [...all.filter((g) => g.application_id !== id), saved]);
      if (!grant) setNewId('');
    });
  };

  return (
    <>
      <Heading>{t('linkedGames.title')}</Heading>
      <Note>{t('linkedGames.description')}</Note>
      {!!problem && (
        <Note problem testID="games-problem">
          {problem}
        </Note>
      )}
      {grants?.length === 0 && <Note>{t('linkedGames.empty')}</Note>}
      {grants?.map((grant) => {
        const id = grant.application_id;
        const name = grant.application_name || grant.application_username;
        return (
          <Fragment key={id}>
            <Row
              title={name}
              detail={
                grant.revoked_at
                  ? t('linkedGames.revoked')
                  : `@${grant.application_username} · ${id}`
              }
            />
            {grant.revoked_at ? (
              <Form>
                <Button
                  title={t('linkedGames.authorize')}
                  kind="plain"
                  disabled={busy}
                  onPress={() => void change(id, grant, true)}
                  testID={`game-authorize-${id}`}
                />
              </Form>
            ) : (
              <>
                <SwitchRow
                  title={t('linkedGames.allowMessages', { name })}
                  value={grant.messaging_enabled}
                  disabled={busy}
                  onChange={(allowed) => void change(id, grant, allowed)}
                  testID={`game-messages-${id}`}
                />
                <Form>
                  <Button
                    title={t('linkedGames.revoke')}
                    kind="danger"
                    disabled={busy}
                    onPress={() => void change(id, grant)}
                    testID={`game-revoke-${id}`}
                  />
                </Form>
              </>
            )}
          </Fragment>
        );
      })}
      <Form>
        <Field
          label={t('linkedGames.applicationID')}
          value={newId}
          onChangeText={setNewId}
          maxLength={128}
          autoCapitalize="none"
          autoCorrect={false}
          editable={!busy}
          testID="game-id"
        />
        <Button
          title={t('linkedGames.authorize')}
          disabled={busy || !newId.trim()}
          onPress={() => void change(newId.trim(), undefined, true)}
          testID="game-authorize"
        />
        <Button
          title={t('applications.refresh')}
          kind="plain"
          busy={busy}
          onPress={() => void refresh()}
          testID="games-refresh"
        />
      </Form>
    </>
  );
}
