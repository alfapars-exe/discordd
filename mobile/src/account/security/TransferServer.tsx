import { useCallback, useEffect, useState } from 'react';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import {
  getOwnershipMembers,
  getOwnershipServer,
  transferServerOwnership,
} from '../../../../client/src/api/serverOwnership';
import { mfaErrorKey } from '../../../../client/src/components/settings/mfaErrorKey';
import { useConfirm } from '../../../../client/src/hooks/useConfirm';
import { useMemberStore } from '../../../../client/src/stores/memberStore';
import { useServerStore } from '../../../../client/src/stores/serverStore';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type { MemberWithRoles, Server } from '../../../../client/src/types';
import type { Routes } from '../../routes';
import { Avatar } from '../../ui/Avatar';
import { Button, Row, SwitchRow } from '../../ui/controls';
import { Page } from '../../ui/Screen';
import { Sheet } from '../../ui/Sheet';
import { useLoad, useOwner, useTask } from '../hooks';
import { ExactField, Form, Loaded, Note, Proof } from '../parts';

const nameOf = (member: MemberWithRoles) => member.display_name || member.username;

type Ownership = { server: Server; members: MemberWithRoles[] };

export function TransferServer() {
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const { serverId } = useRoute<RouteProp<Routes, 'TransferServer'>>().params;
  const confirm = useConfirm();
  const toast = useToastStore((s) => s.addToast);
  const { id: owner, current } = useOwner();

  const load = useCallback(
    async (me: string, isCurrent: () => boolean) => {
      const [server, members] = await Promise.all([
        getOwnershipServer(serverId, isCurrent),
        getOwnershipMembers(serverId, isCurrent),
      ]);
      const mine = server.data?.id === serverId && server.data.owner_id === me;
      if (!mine || !members.data) return { success: false };
      const others = members.data.filter((member) => member.id !== me);
      return { success: true, data: { server: server.data, members: others } as Ownership };
    },
    [serverId],
  );
  const { data, loading, failed, refresh } = useLoad(load);
  const ready = failed ? undefined : data;

  const [target, setTarget] = useState<MemberWithRoles>();
  const [choosing, setChoosing] = useState(false);
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [typed, setTyped] = useState('');
  const [agreed, setAgreed] = useState(false);
  const [error, setError] = useState('');
  const [busy, run] = useTask();

  const title = t('ownership.title');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  const transfer = () =>
    run(async () => {
      if (!ready || !target) return;
      const sure = await confirm({
        title,
        message: t('ownership.finalConfirm', {
          server: ready.server.name,
          target: nameOf(target),
          id: target.id,
        }),
        confirmLabel: t('ownership.transfer'),
        cancelLabel: t('sessions.cancel'),
        danger: true,
      });
      if (!sure || !current()) return;
      setError('');
      const result = await transferServerOwnership(
        owner,
        serverId,
        target.id,
        password,
        code.trim(),
        typed,
        current,
      );
      if (!current()) return;
      const server = result.data;
      if (!result.success || server?.id !== serverId || server.owner_id !== target.id) {
        setError(t(mfaErrorKey(result.code) ?? 'ownership.error'));
        return refresh();
      }
      useServerStore.getState().handleServerUpdate(server);
      void useMemberStore.getState().fetchMembers(serverId, true);
      toast('success', t('ownership.success'));
      navigation.goBack();
    });

  return (
    <Page>
      <Form>
        <Note>{ready?.server.name}</Note>
        <Note>{t('ownership.warning')}</Note>
        <Loaded
          loading={loading}
          failed={failed}
          error={t('ownership.loadError')}
          refresh={t('ownership.refresh')}
          onRefresh={() => void refresh()}
        />
      </Form>
      {ready && (
        <>
          <Row
            title={t('ownership.target')}
            detail={target ? `${nameOf(target)} (@${target.username})` : t('ownership.choose')}
            icon="person"
            onPress={() => setChoosing(true)}
            testID="transfer-target"
          />
          <Form>
            <Note>{t('ownership.eligibility')}</Note>
            <Proof password={password} code={code} onPassword={setPassword} onCode={setCode} />
            <ExactField
              label={t('ownership.type')}
              value={typed}
              onChangeText={setTyped}
              testID="type-transfer"
            />
          </Form>
          <SwitchRow
            title={t('ownership.consent')}
            value={agreed}
            onChange={setAgreed}
            testID="agree-transfer"
          />
        </>
      )}
      <Form>
        <Note tone="error" testID="error">
          {error}
        </Note>
        <Button
          title={t('ownership.transfer')}
          kind="danger"
          busy={busy}
          disabled={!ready || !target || !password || typed !== 'TRANSFER' || !agreed}
          onPress={() => void transfer()}
          testID="transfer"
        />
      </Form>
      <Sheet open={choosing} onClose={() => setChoosing(false)} title={t('ownership.target')}>
        <Members
          members={ready?.members ?? []}
          onChoose={(member) => {
            setTarget(member);
            setChoosing(false);
          }}
        />
      </Sheet>
    </Page>
  );
}

const SHOWN = 50;

/** The first of the members that match; the search finds the others. */
function Members({
  members,
  onChoose,
}: {
  members: MemberWithRoles[];
  onChoose: (member: MemberWithRoles) => void;
}) {
  const { t } = useTranslation(['settings', 'common']);
  const [query, setQuery] = useState('');
  const words = query.trim().toLocaleLowerCase();
  const found = members.filter((member) =>
    `${member.display_name ?? ''} ${member.username} ${member.id}`
      .toLocaleLowerCase()
      .includes(words),
  );
  return (
    <>
      <Form>
        <ExactField
          label={t('ownership.searchMembers')}
          value={query}
          onChangeText={setQuery}
          testID="search-members"
        />
        {!found.length && <Note>{t('common:noResults')}</Note>}
      </Form>
      {found.slice(0, SHOWN).map((member) => (
        <Row
          key={member.id}
          title={nameOf(member)}
          detail={`@${member.username}`}
          start={<Avatar name={nameOf(member)} url={member.avatar_url} size={36} />}
          onPress={() => onChoose(member)}
          testID={`member-${member.id}`}
        />
      ))}
    </>
  );
}
