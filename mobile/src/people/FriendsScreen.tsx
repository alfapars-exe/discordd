import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import type { FriendshipWithUser } from '../../../client/src/types';
import { getAuthGeneration } from '../../../client/src/api/client';
import {
  getRecommendations,
  type PersonalizationRecommendations,
} from '../../../client/src/api/personalization';
import {
  INTRO_MAX_LENGTH,
  sendIntroMessage,
} from '../../../client/src/components/friends/sendIntroMessage';
import { useBlockedUsers } from '../../../client/src/hooks/useBlockedUsers';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { Button, Field, Heading, IconButton, Row } from '../ui/controls';
import { Segments } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';
import { friendProblem, openDm, tell, useBusy } from './actions';
import { matches, memberName } from './names';
import { Note, PersonRow } from './Person';

export function FriendsScreen() {
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const title = t('friends');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  return (
    <Page>
      <Suggestions />
      <FriendsList />
    </Page>
  );
}

type Tab = 'online' | 'all' | 'pending' | 'blocked';
const none: FriendshipWithUser[] = [];

/**
 * Friends, requests and blocked people. It neither scrolls nor has a title of its
 * own: place it in a page that scrolls.
 */
export function FriendsList() {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const [tab, setTab] = useState<Tab>('online');
  const [query, setQuery] = useState('');
  const [adding, setAdding] = useState(false);
  const me = useAuthStore((s) => s.user?.id);
  // What the last account left behind is not shown to this one.
  const mine = useFriendStore((s) => s.ownerId === me && s.authGeneration === getAuthGeneration());
  const store = useFriendStore();
  const friends = mine ? store.friends : none;
  const incoming = mine ? store.incoming : none;
  const outgoing = mine ? store.outgoing : none;
  const blocked = useBlockStore((s) => s.blockedUserIds.length);
  const { fetchFriends, fetchRequests } = store;
  useEffect(() => {
    void fetchFriends();
    void fetchRequests();
  }, [fetchFriends, fetchRequests]);

  const online = friends.filter((friend) => friend.user_status !== 'offline');
  const count = (title: string, number: number) => (number > 0 ? `${title} (${number})` : title);
  const found = (tab === 'online' ? online : friends).filter((friend) => matches(friend, query));

  return (
    <>
      <Row
        title={t('addFriend')}
        icon="plus"
        onPress={() => setAdding(true)}
        testID="friends-add"
      />
      <Segments
        value={tab}
        choices={[
          { value: 'online', title: count(t('friendsOnline'), online.length) },
          { value: 'all', title: count(t('friendsAll'), friends.length) },
          {
            value: 'pending',
            title: count(t('friendsPending'), incoming.length + outgoing.length),
          },
          { value: 'blocked', title: count(t('friendsBlocked'), blocked) },
        ]}
        onChange={(next) => {
          setTab(next);
          setQuery('');
        }}
        testID="friends-tab"
      />
      {(tab === 'online' || tab === 'all') && (
        <>
          <View style={styles.search}>
            <Field
              label={t('friendSearchPlaceholder')}
              value={query}
              onChangeText={setQuery}
              autoCapitalize="none"
              autoCorrect={false}
              testID="friend-search"
            />
          </View>
          {mine && store.friendsStatus === 'error' ? (
            <Note text={t('somethingWentWrong')} onRetry={() => void fetchFriends()} />
          ) : (
            found.length === 0 && (
              <Note
                text={
                  !mine || store.friendsStatus !== 'ready'
                    ? t('loading')
                    : query
                    ? t('noResults')
                    : friends.length > 0
                    ? t('noOnlineFriends')
                    : `${t('noFriendsYet')}\n${t('noFriendsHint')}`
                }
              />
            )
          )}
          <Some
            key={tab}
            people={found}
            render={(friend) => <Friend key={friend.id} {...{ friend }} />}
          />
        </>
      )}
      {tab === 'pending' && (
        <>
          {mine && store.requestsStatus === 'error' ? (
            <Note text={t('phone:people.requestsError')} onRetry={() => void fetchRequests()} />
          ) : (
            incoming.length + outgoing.length === 0 && (
              <Note
                text={t(mine && store.requestsStatus === 'ready' ? 'noPendingRequests' : 'loading')}
              />
            )
          )}
          {incoming.length > 0 && <Heading>{t('friendsIncoming')}</Heading>}
          <Some
            people={incoming}
            render={(request) => <Request key={request.id} request={request} answer />}
          />
          {outgoing.length > 0 && <Heading>{t('friendsOutgoing')}</Heading>}
          <Some
            people={outgoing}
            render={(request) => <Request key={request.id} request={request} />}
          />
        </>
      )}
      {tab === 'blocked' && <Blocked />}
      {adding && <AddFriend onClose={() => setAdding(false)} />}
    </>
  );
}

const STEP = 30;

/** The first of many, and a button for more: these lists do not scroll by themselves. */
export function Some<T>({
  people,
  render,
}: {
  people: readonly T[];
  render: (person: T) => React.ReactNode;
}) {
  const { t } = useTranslation('common');
  const [shown, setShown] = useState(STEP);
  return (
    <>
      {people.slice(0, shown).map(render)}
      {people.length > shown && (
        <Row
          title={`${t('showMore')} (${people.length - shown})`}
          icon="plus"
          onPress={() => setShown((now) => now + STEP)}
          testID="show-more"
        />
      )}
    </>
  );
}

function Friend({ friend }: { friend: FriendshipWithUser }) {
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const { busy, run } = useBusy();
  const status = friend.user_status ?? 'offline';
  return (
    <PersonRow
      id={friend.user_id}
      name={memberName(friend)}
      avatarUrl={friend.avatar_url}
      status={status}
      detail={friend.user_custom_status || t(status)}
      onPress={() => navigation.navigate('Profile', { userId: friend.user_id })}
      end={
        <IconButton
          icon="message"
          label={t('sendMessage')}
          disabled={busy}
          onPress={() => void run(() => openDm(friend.user_id, memberName(friend)))}
          testID={`friend-message-${friend.user_id}`}
        />
      }
      testID={`friend-${friend.user_id}`}
    />
  );
}

function Request({ request, answer }: { request: FriendshipWithUser; answer?: boolean }) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const navigation = useNavigation();
  const { busy, run } = useBusy();
  const { acceptRequest, declineRequest } = useFriendStore.getState();
  return (
    <PersonRow
      id={request.user_id}
      name={memberName(request)}
      avatarUrl={request.avatar_url}
      detail={`@${request.username}`}
      onPress={() => navigation.navigate('Profile', { userId: request.user_id })}
      end={
        <View style={styles.answers}>
          {answer && (
            <IconButton
              icon="check"
              label={t('friendAccept')}
              disabled={busy}
              onPress={() => void run(() => tell(acceptRequest(request.id)))}
              testID={`accept-${request.user_id}`}
            />
          )}
          <IconButton
            icon="close"
            label={t(answer ? 'friendDecline' : 'cancelRequest')}
            disabled={busy}
            onPress={() => void run(() => tell(declineRequest(request.id)))}
            testID={`decline-${request.user_id}`}
          />
        </View>
      }
      testID={`request-${request.user_id}`}
    />
  );
}

function Blocked() {
  const { t } = useTranslation('common');
  const { blockedUsers, isLoading, failed, retry } = useBlockedUsers();
  const { busy, run } = useBusy();
  const unblock = (id: string) => tell(useBlockStore.getState().unblockUser(id));
  if (failed) return <Note text={t('phone:people.blockedError')} onRetry={retry} />;
  if (blockedUsers.length === 0) {
    return <Note text={t(isLoading ? 'loading' : 'noBlockedUsers')} />;
  }
  return (
    <Some
      people={blockedUsers}
      render={(person) => (
        <PersonRow
          key={person.user_id}
          id={person.user_id}
          name={memberName(person)}
          avatarUrl={person.avatar_url}
          detail={`@${person.username}`}
          end={
            <Button
              title={t('unblock')}
              kind="plain"
              disabled={busy}
              onPress={() => void run(() => unblock(person.user_id))}
              testID={`unblock-${person.user_id}`}
            />
          }
        />
      )}
    />
  );
}

function AddFriend({ onClose }: { onClose: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const [name, setName] = useState('');
  const [intro, setIntro] = useState('');
  const [result, setResult] = useState<{ sent?: string; error?: string }>({});
  const { busy, run } = useBusy();
  const greets = usePreferencesStore(
    (s) =>
      s.get<{ personalizedFriendMessages?: boolean }>('privacy')?.personalizedFriendMessages !==
      false,
  );
  const send = async () => {
    const username = name.trim();
    if (!username) return;
    setResult({});
    const answer = await useFriendStore.getState().sendRequest(username);
    if (!answer.success) return setResult({ error: friendProblem(answer) });
    setResult({ sent: t('friendRequestSent', { username }) });
    setName('');
    setIntro('');
    if (greets && intro.trim() && answer.friendship) {
      void sendIntroMessage(answer.friendship.user_id, intro);
    }
  };
  return (
    <Sheet open onClose={onClose} title={t('addFriend')}>
      <View style={styles.form}>
        <Text style={styles.text}>{t('addFriendDesc')}</Text>
        <Field
          label={t('addFriendPlaceholder')}
          value={name}
          onChangeText={setName}
          autoCapitalize="none"
          autoCorrect={false}
          error={result.error}
          testID="add-friend-name"
        />
        {greets && (
          <Field
            label={t('friendIntroPlaceholder')}
            value={intro}
            onChangeText={setIntro}
            maxLength={INTRO_MAX_LENGTH}
            multiline
            testID="add-friend-intro"
          />
        )}
        {!!result.sent && (
          <Text accessibilityLiveRegion="polite" style={styles.good}>
            {result.sent}
          </Text>
        )}
        <Button
          title={t('friendSendRequest')}
          busy={busy}
          disabled={!name.trim()}
          onPress={() => void run(send)}
          testID="add-friend-send"
        />
      </View>
    </Sheet>
  );
}

/** What HiChat suggests doing next, for those who allow it. */
function Suggestions() {
  const { t } = useTranslation('common');
  const [items, setItems] = useState<PersonalizationRecommendations['items']>([]);
  useEffect(() => {
    let current = true;
    void getRecommendations().then(({ data }) => {
      if (current && data?.enabled) setItems(data.items);
    });
    return () => {
      current = false;
    };
  }, []);
  if (items.length === 0) return null;
  return (
    <>
      <Heading>{t('personalizedSuggestions.title')}</Heading>
      {items.map((item) => (
        <Row key={item} title={t(`personalizedSuggestions.${item}`)} icon="friends" />
      ))}
    </>
  );
}

const useStyles = themed((theme) => ({
  search: { paddingHorizontal: space[4], paddingBottom: space[2] },
  answers: { flexDirection: 'row' },
  form: { padding: space[4], gap: space[3] },
  text: { color: theme.text, fontSize: 15 },
  good: { color: theme.good },
}));
