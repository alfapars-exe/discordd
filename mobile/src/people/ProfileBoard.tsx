import { useEffect, useState } from 'react';
import { Linking, Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  getUserProfileShowcase,
  type ProfileShowcase,
  type ProfileWidget,
} from '../../../client/src/api/profile';
import { Segments } from '../ui/inputs';
import { radius, space, target, themed } from '../ui/theme';
import { Gradient } from './Gradient';
import { Note, useGame } from './Person';

type Tab = 'board' | 'activity' | 'wishlist';
type Loaded = { value?: ProfileShowcase; failed?: boolean };

/**
 * What someone put on their profile. The shared useUserProfileShowcase() answers
 * null both while loading and after a failure, so this asks for itself.
 */
function useShowcase(userId: string, serverId?: string) {
  const [state, setState] = useState<Loaded>({});
  const [round, setRound] = useState(0);
  useEffect(() => {
    let current = true;
    void getUserProfileShowcase(userId, serverId).then((answer) => {
      if (!current) return;
      setState(answer.success ? { value: answer.data ?? nothing } : { failed: true });
    });
    const changed = (event: Event) => {
      const { detail } = event as CustomEvent<{ userId?: string }>;
      if (detail?.userId === userId) setRound((n) => n + 1);
    };
    window.addEventListener('hichat:profile-invalidated', changed);
    return () => {
      current = false;
      window.removeEventListener('hichat:profile-invalidated', changed);
    };
  }, [userId, serverId, round]);
  const retry = () => {
    setState({});
    setRound((n) => n + 1);
  };
  return { ...state, retry };
}
const nothing: ProfileShowcase = {
  theme: { primary: '', secondary: '' },
  widgets: [],
  links: [],
  version: 0,
};

/** These addresses are typed in by people: only web pages are opened. */
const isWeb = (url?: string) => !!url && /^https?:\/\//i.test(url);
const visit = (url: string) => void Linking.openURL(url).catch(() => {});

export function ProfileBoard({
  userId,
  serverId,
  offline,
}: {
  userId: string;
  serverId?: string;
  offline: boolean;
}) {
  const { t } = useTranslation();
  const [tab, setTab] = useState<Tab>('board');
  const { value, failed, retry } = useShowcase(userId, serverId);
  const tabs = (['board', 'activity', 'wishlist'] as const).map((id) => ({
    value: id,
    title: t(`settings:profileTab_${id}`),
  }));
  return (
    <>
      <Segments value={tab} choices={tabs} onChange={setTab} testID="profile-tab" />
      {tab === 'activity' && (
        <Activity
          userId={userId}
          serverId={serverId}
          offline={offline}
          watching={value?.watching}
        />
      )}
      {failed ? (
        <Note text={t('settings:profileShowcaseLoadError')} onRetry={retry} />
      ) : !value ? (
        <Note text={t('common:loading')} />
      ) : tab === 'board' ? (
        <Board showcase={value} />
      ) : (
        tab === 'wishlist' && <Wishlist widgets={value.widgets} />
      )}
    </>
  );
}

function Board({ showcase: { theme, widgets, links } }: { showcase: ProfileShowcase }) {
  const styles = useStyles();
  const { t } = useTranslation();
  const visible = links.filter((link) => link.visible !== false);
  if (widgets.length + visible.length === 0) {
    return <Note text={t('phone:people.boardEmpty')} />;
  }
  return (
    <View style={styles.board}>
      {!!theme.primary && !!theme.secondary && (
        <View style={styles.stripe}>
          <Gradient colors={[theme.primary, theme.secondary]} />
        </View>
      )}
      {widgets.map((widget) => (
        <Widget key={widget.id} widget={widget} />
      ))}
      {visible.map((link) => (
        <Card
          key={link.id}
          title={link.label}
          detail={link.url}
          url={link.url}
          testID={`link-${link.id}`}
        />
      ))}
    </View>
  );
}

function Widget({ widget }: { widget: ProfileWidget }) {
  const { t } = useTranslation();
  const { id, type, title, game, items, url } = widget;
  const kind = t(`settings:profileWidget_${type}`);
  const lines = [title && game, items?.join(' · '), url].filter(Boolean);
  return (
    <Card
      kind={kind}
      title={title || game || kind}
      detail={lines.join('\n')}
      url={url}
      testID={`widget-${id}`}
    />
  );
}

function Wishlist({ widgets }: { widgets: ProfileWidget[] }) {
  const styles = useStyles();
  const { t } = useTranslation();
  const wanted = widgets.filter(({ type }) => type === 'wishlist');
  const games = wanted.flatMap(({ items, game }) => items ?? (game ? [game] : []));
  if (games.length === 0) return <Note text={t('phone:people.wishlistEmpty')} />;
  return (
    <View style={styles.board} testID="wishlist">
      {games.map((game, index) => (
        <Card key={`${index} ${game}`} title={game} />
      ))}
    </View>
  );
}

function Activity({
  userId,
  serverId,
  offline,
  watching,
}: {
  userId: string;
  serverId?: string;
  offline: boolean;
  watching?: string;
}) {
  const styles = useStyles();
  const { t } = useTranslation();
  const game = useGame(userId, serverId);
  const playing = offline ? undefined : game;
  if (!playing && !watching) return <Note text={t('phone:people.activityEmpty')} />;
  return (
    <View style={styles.board} testID="activity">
      {!!playing && <Card title={t('common:gameActivityPlaying', { name: playing })} />}
      {!!watching && <Card title={`▶ ${watching}`} />}
    </View>
  );
}

type CardProps = { kind?: string; title: string; detail?: string; url?: string; testID?: string };

function Card({ kind, title, detail, url, testID }: CardProps) {
  const styles = useStyles();
  const link = isWeb(url) ? url : undefined;
  return (
    <Pressable
      accessibilityRole={link ? 'link' : undefined}
      disabled={!link}
      onPress={() => link && visit(link)}
      style={styles.card}
      testID={testID}
    >
      {!!kind && kind !== title && <Text style={styles.quiet}>{kind}</Text>}
      <Text style={styles.title}>{title}</Text>
      {!!detail && <Text style={link ? styles.link : styles.quiet}>{detail}</Text>}
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  board: { paddingHorizontal: space[4], gap: space[2] },
  stripe: { height: 6, borderRadius: 3, overflow: 'hidden' },
  card: {
    minHeight: target.touch,
    justifyContent: 'center',
    padding: space[3],
    borderRadius: radius.control,
    backgroundColor: theme.surface,
  },
  title: { color: theme.title, fontSize: 16, fontWeight: '700' },
  quiet: { color: theme.muted, fontSize: 13 },
  link: { color: theme.primary, fontSize: 13 },
}));
