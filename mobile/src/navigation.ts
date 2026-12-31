/**
 * What is open lives in the shared `uiStore.destination`: live events decide by
 * it what counts as read and what makes a sound. This file keeps it and the
 * phone's pages the same, whichever of the two changes.
 *
 * To open a conversation from anywhere: `useUIStore.getState().openTab(...)`.
 */
import { createNavigationContainerRef, StackActions } from '@react-navigation/native';
import {
  HOME_DESTINATION,
  useUIStore,
  type Destination,
  type TabType,
} from '../../client/src/stores/uiStore';
import { useServerStore } from '../../client/src/stores/serverStore';
import type { Routes, TabRoutes } from './routes';

export const navigation = createNavigationContainerRef<Routes>();

const conversations: Partial<Record<TabType, keyof Routes>> = {
  text: 'Chat',
  voice: 'Voice',
  screen: 'Voice',
  audit: 'AuditLog',
  dm: 'Dm',
  'group-dm': 'GroupDm',
  p2p: 'Call',
};
const tabs: Partial<Record<Destination['type'], keyof TabRoutes>> = {
  'server-home': 'Servers',
  friends: 'Messages',
  inbox: 'Inbox',
  notifications: 'Inbox',
};

type Route = { name: string; params?: object };
type Conversation = { channelId: string; name: string; serverId?: string };

function destinationOf(route: Route): Destination | undefined {
  const type = (Object.keys(conversations) as TabType[]).find(
    (kind) => conversations[kind] === route.name,
  );
  if (!type) return undefined;
  const { channelId, name, serverId } = route.params as Conversation;
  const server = useServerStore.getState().servers.find((s) => s.id === serverId);
  return {
    type,
    channelId,
    label: name,
    serverInfo: server && {
      serverId: server.id,
      serverName: server.name,
      serverIconUrl: server.icon_url,
    },
  };
}

const same = (a: Destination, b: Destination) =>
  a.channelId === b.channelId &&
  (a.type === b.type || conversations[a.type as TabType] === conversations[b.type as TabType]);

let following = false;

/** After a page opened or closed: the conversation that is on top now is the open one. */
export function followPages() {
  const routes: Route[] = navigation.getRootState()?.routes ?? [];
  let next: Destination = HOME_DESTINATION;
  for (const route of routes) next = destinationOf(route) ?? next;
  const ui = useUIStore.getState();
  if (same(next, ui.destination)) return;
  following = true;
  try {
    ui.navigate(next);
  } finally {
    following = false;
  }
}

function open(destination: Destination) {
  if (!navigation.isReady()) return;
  const { type, channelId, label, serverInfo } = destination;
  const tab = tabs[type];
  if (tab) {
    navigation.dispatch(StackActions.popTo('Tabs', { screen: tab }));
    return;
  }
  if (type === 'saved') {
    navigation.navigate('Saved');
    return;
  }
  const page = conversations[type as TabType];
  if (!page) return;
  const params: Conversation = { channelId, name: label, serverId: serverInfo?.serverId };
  const top: Route | undefined = navigation.getRootState()?.routes.at(-1);
  const known = top && destinationOf(top);
  navigation.dispatch(
    known && same(known, destination)
      ? StackActions.replace(page, params)
      : StackActions.push(page, params),
  );
}

/** Opens the pages that shared code asks for. Returns how to stop. */
export function followDestinations(): () => void {
  return useUIStore.subscribe((now, before) => {
    if (!following && now.navigationRevision !== before.navigationRevision) open(now.destination);
  });
}
