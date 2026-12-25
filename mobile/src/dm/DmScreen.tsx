import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { View } from 'react-native';
import { useFocusEffect, useNavigation } from '@react-navigation/native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { listUserDevices } from '../../../client/src/api/e2ee';
import DMChatProvider from '../../../client/src/components/dm/DMChatProvider';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import type { DMChannelWithUser } from '../../../client/src/types';
import { Conversation } from '../chat/Conversation';
import { tell, useBusy } from '../people/actions';
import type { Routes } from '../routes';
import { useSocket } from '../Session';
import { Button, IconButton } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { themed } from '../ui/theme';
import { CallButtons } from '../voice/CallButtons';
import { Banner } from './Banner';
import { changeDm, dmName, isNotes, toastError, useDm } from './dms';
import { TRUST_TEXT, useTrustAlert } from './trust';

type Props = NativeStackScreenProps<Routes, 'Dm'>;

/** One direct conversation, or the notes to oneself. */
export function DmScreen({ route, navigation }: Props) {
  const { t } = useTranslation(['chat', 'dm']);
  const { channelId, name } = route.params;
  const { sendDMTyping } = useSocket();
  const me = useAuthStore((s) => s.user?.id);
  const dm = useDm(channelId);
  const title = dm ? dmName(dm) : name;
  const notes = isNotes(dm, me);
  const notice = useNotice(dm, me);
  useOpened(channelId);
  // Asked for before the messages are fetched, which already counts as reading them.
  const [unread] = useState(() => useDMStore.getState().dmUnreadCounts[channelId] ?? 0);
  const onRead = useCallback(() => useDMStore.getState().clearDMUnread(channelId), [channelId]);

  const known = !!dm;
  useEffect(
    () =>
      navigation.setOptions({ title, headerRight: known ? headerOf(channelId, notes) : undefined }),
    [navigation, title, known, channelId, notes],
  );

  if (!dm) return <Missing />;
  return (
    <DMChatProvider channelId={channelId} channelName={title} sendDMTyping={sendDMTyping}>
      {!notes && <KeyWarnings dm={dm} />}
      <Conversation
        encrypted={dm.e2ee_enabled}
        welcome={notes ? t('dm:myNotesHint') : t('chat:welcomeDM', { user: title })}
        placeholder={notes ? title : t('chat:dmPlaceholder', { user: title })}
        notice={notice}
        unread={unread}
        onRead={onRead}
      />
    </DMChatProvider>
  );
}

const headerOf = (channelId: string, notes: boolean) => () =>
  <HeaderActions channelId={channelId} notes={notes} />;

function HeaderActions({ channelId, notes }: { channelId: string; notes: boolean }) {
  const styles = useStyles();
  const { t } = useTranslation(['chat', 'phone']);
  const navigation = useNavigation();
  return (
    <View style={styles.actions}>
      {!notes && <CallButtons channelId={channelId} />}
      {!notes && (
        <IconButton
          icon="search"
          label={t('searchMessages')}
          onPress={() => navigation.navigate('DmSearch', { channelId })}
          testID="open-search"
        />
      )}
      <IconButton
        icon="members"
        label={t('phone:dm.details')}
        onPress={() => navigation.navigate('DmDetails', { channelId })}
        testID="open-details"
      />
    </View>
  );
}

/** Tells the store what is being read, so that its messages do not count as unread. */
function useOpened(channelId: string) {
  const keys = useE2EEStore((s) => s.initStatus);
  const before = useRef(keys);
  useFocusEffect(
    useCallback(() => {
      const { selectDM } = useDMStore.getState();
      selectDM(channelId);
      return () => selectDM(null);
    }, [channelId]),
  );
  // What was fetched before this phone's keys were ready could not be read.
  useEffect(() => {
    const wasReady = before.current === 'ready';
    before.current = keys;
    if (keys !== 'ready' || wasReady) return;
    const { invalidateMessages, fetchMessages } = useDMStore.getState();
    invalidateMessages(channelId);
    void fetchMessages(channelId);
  }, [channelId, keys]);
}

/** The conversation is not in the list: it is still loading, or it is gone. */
function Missing() {
  const { t } = useTranslation('common');
  const [asked, setAsked] = useState(false);
  const load = useCallback(async () => {
    setAsked(false);
    await useDMStore.getState().fetchChannels();
    setAsked(true);
  }, []);
  useEffect(() => void load(), [load]);
  return (
    <ListState
      loading={!asked}
      error={asked && t('dmOpenFailed')}
      empty=""
      onRetry={() => void load()}
    />
  );
}

/** Warns when the other side has no keys yet, or when their keys are not the known ones. */
function KeyWarnings({ dm }: { dm: DMChannelWithUser }) {
  const { t } = useTranslation('e2ee');
  const navigation = useNavigation();
  const alert = useTrustAlert(dm.other_user.id);
  const [noKeys, setNoKeys] = useState(false);
  const { id } = dm.other_user;
  useEffect(() => {
    let left = false;
    setNoKeys(false);
    if (dm.e2ee_enabled)
      listUserDevices(id).then(
        (answer) => !left && setNoKeys(!answer.success || !answer.data?.length),
        () => {},
      );
    return () => {
      left = true;
    };
  }, [id, dm.e2ee_enabled]);
  return (
    <>
      {noKeys && <Banner warning text={t('recipientNoKeysBanner')} testID="no-keys" />}
      {alert && (
        <Banner warning text={t(TRUST_TEXT[alert.kind])} testID="trust-alert">
          <Button
            title={t('verifyAction')}
            kind="plain"
            onPress={() => navigation.navigate('SafetyNumber', { userId: id })}
            testID="verify"
          />
        </Banner>
      )}
    </>
  );
}

/** What stands in place of the composer while nothing can be written. */
function useNotice(dm: DMChannelWithUser | undefined, me: string | undefined): ReactNode {
  const { t } = useTranslation('dm');
  const { busy, run } = useBusy();
  const blocked = useBlockStore((s) => !!dm && s.blockedUserIds.includes(dm.other_user.id));
  if (!dm) return null;
  const { id, other_user: person } = dm;
  const { blockUser, unblockUser } = useBlockStore.getState();
  const accept = () =>
    changeDm(id, useDMStore.getState().acceptDMRequest(id), (now) => now?.status === 'accepted');
  const decline = () => changeDm(id, useDMStore.getState().declineDMRequest(id), (now) => !now);
  const block = async () => {
    if (await blockUser(person.id)) await decline();
    else toastError();
  };

  if (dm.status === 'pending' && dm.initiated_by === me)
    return <Banner text={t('dmRequestWaiting')} testID="request-waiting" />;
  if (dm.status === 'pending')
    return (
      <Banner text={t('dmRequestReceived', { name: dmName(dm) })} testID="request-received">
        <Button
          title={t('dmRequestAccept')}
          busy={busy}
          onPress={() => void run(accept)}
          testID="request-accept"
        />
        <Button
          title={t('dmRequestDecline')}
          kind="plain"
          disabled={busy}
          onPress={() => void run(decline)}
          testID="request-decline"
        />
        <Button
          title={t('blockUser')}
          kind="danger"
          disabled={busy}
          onPress={() => void run(block)}
          testID="request-block"
        />
      </Banner>
    );
  if (blocked)
    return (
      <Banner text={t('phone:dm.blocked', { name: dmName(dm) })} testID="blocked">
        <Button
          title={t('unblockUser')}
          kind="plain"
          busy={busy}
          onPress={() => void run(() => tell(unblockUser(person.id)))}
          testID="unblock"
        />
      </Banner>
    );
  return null;
}

const useStyles = themed(() => ({ actions: { flexDirection: 'row' } }));
