import { useCallback, useEffect, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import type { MemberWithRoles, Server } from '../../../client/src/types';
import { getAuthGeneration } from '../../../client/src/api/client';
import {
  getOwnershipMembers,
  getOwnershipServer,
  transferServerOwnership,
} from '../../../client/src/api/serverOwnership';
import { mfaErrorKey } from '../../../client/src/components/settings/mfaErrorKey';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useMemberStore } from '../../../client/src/stores/memberStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { Button, Field, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Sheet } from '../ui/Sheet';
import { space, themed, useTheme } from '../ui/theme';
import { useBusy } from './actions';
import { Some } from './FriendsScreen';
import { matches, memberName } from './names';
import { Note } from './Person';

/** Gives the server to someone else, for good. */
export function OwnershipSection({ serverId }: { serverId: string }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const confirm = useConfirm();
  const me = useAuthStore((s) => s.user?.id);
  const { busy, run } = useBusy();
  const [server, setServer] = useState<Server>();
  const [members, setMembers] = useState<MemberWithRoles[]>([]);
  const [target, setTarget] = useState<MemberWithRoles>();
  const [query, setQuery] = useState('');
  const [choosing, setChoosing] = useState(false);
  const [password, setPassword] = useState('');
  const [code, setCode] = useState('');
  const [text, setText] = useState('');
  const [consent, setConsent] = useState(false);
  const [error, setError] = useState<string>();

  // Nothing is sent or shown for another account, or once the page is gone.
  const [generation] = useState(getAuthGeneration);
  const alive = useRef(true);
  const current = useCallback(
    () =>
      alive.current &&
      getAuthGeneration() === generation &&
      useAuthStore.getState().user?.id === me,
    [generation, me],
  );
  const load = useCallback(async () => {
    const [detail, list] = await Promise.all([
      getOwnershipServer(serverId, current),
      getOwnershipMembers(serverId, current),
    ]);
    if (!current()) return;
    const own = detail.data?.id === serverId && detail.data.owner_id === me;
    const loaded = detail.success && own && list.success && list.data;
    setServer(loaded ? detail.data : undefined);
    setMembers(loaded ? loaded.filter(({ id }) => id !== me) : []);
    setTarget(undefined);
    setError(loaded ? undefined : t('ownership.loadError'));
  }, [serverId, me, current, t]);
  useEffect(() => {
    alive.current = true;
    void load();
    return () => {
      alive.current = false;
    };
  }, [load]);

  const transfer = async () => {
    if (!server || !target || !me) return;
    const sure = await confirm({
      title: t('ownership.title'),
      message: t('ownership.finalConfirm', {
        server: server.name,
        target: target.display_name || target.username,
        id: target.id,
      }),
      confirmLabel: t('ownership.transfer'),
      danger: true,
    });
    if (!sure || !current()) return;
    setError(undefined);
    const answer = await transferServerOwnership(
      me,
      serverId,
      target.id,
      password,
      code,
      text,
      current,
    );
    if (!current()) return;
    if (!answer.success || answer.data?.id !== serverId || answer.data.owner_id !== target.id) {
      // It may have happened all the same: who owns the server has to be asked again.
      setServer(undefined);
      setError(t(mfaErrorKey(answer.code) ?? 'ownership.error'));
      return;
    }
    useToastStore.getState().addToast('success', t('ownership.success'));
    navigation.goBack();
    useServerStore.getState().handleServerUpdate(answer.data);
    void useMemberStore.getState().fetchMembers(serverId, true);
  };

  return (
    <View style={styles.page}>
      <Text style={styles.text}>{t('ownership.warning')}</Text>
      {error ? (
        <Note text={error} onRetry={() => void run(load)} />
      ) : (
        !server && <Note text={t('loading')} />
      )}
      {server && (
        <>
          <Row
            title={t('ownership.target')}
            detail={target ? `${memberName(target)} (@${target.username})` : t('ownership.choose')}
            icon="person"
            end={<Icon name="forward" />}
            onPress={() => setChoosing(true)}
            testID="owner-target"
          />
          <Text style={styles.quiet}>{t('ownership.eligibility')}</Text>
          <Field
            label={t('currentPassword')}
            value={password}
            onChangeText={setPassword}
            secureTextEntry
            autoComplete="current-password"
            testID="owner-password"
          />
          <Field
            label={t('mfa.code')}
            value={code}
            onChangeText={setCode}
            maxLength={64}
            autoCapitalize="none"
            autoComplete="one-time-code"
            testID="owner-code"
          />
          <Text style={styles.quiet}>{t('sessions.factorHint')}</Text>
          <Field
            label={t('ownership.type')}
            value={text}
            onChangeText={setText}
            autoCapitalize="characters"
            autoCorrect={false}
            testID="owner-text"
          />
          <SwitchRow
            title={t('ownership.consent')}
            value={consent}
            onChange={setConsent}
            testID="owner-consent"
          />
          <Button
            title={t('ownership.transfer')}
            kind="danger"
            busy={busy}
            disabled={!target || !password || text !== 'TRANSFER' || !consent}
            onPress={() => void run(transfer)}
            testID="owner-send"
          />
        </>
      )}
      <Sheet open={choosing} onClose={() => setChoosing(false)} title={t('ownership.target')}>
        <View style={styles.search}>
          <Field
            label={t('ownership.searchMembers')}
            value={query}
            onChangeText={setQuery}
            autoCapitalize="none"
            testID="owner-search"
          />
        </View>
        <Some
          key={query}
          people={members.filter((member) => matches(member, query))}
          render={(member) => (
            <Row
              key={member.id}
              title={memberName(member)}
              detail={`@${member.username} · ${member.id}`}
              end={target?.id === member.id && <Icon name="check" color={theme.primary} />}
              onPress={() => {
                setTarget(member);
                setChoosing(false);
              }}
              testID={`owner-${member.id}`}
            />
          )}
        />
      </Sheet>
    </View>
  );
}

const useStyles = themed((theme) => ({
  page: { padding: space[4], gap: space[3] },
  text: { color: theme.warning, fontSize: 15 },
  quiet: { color: theme.muted, fontSize: 13 },
  search: { padding: space[4] },
}));
