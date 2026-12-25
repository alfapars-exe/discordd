import {
  BottomTabBar,
  createBottomTabNavigator,
  type BottomTabBarProps,
} from '@react-navigation/bottom-tabs';
import { useTranslation } from 'react-i18next';
import { formatNotificationBadge } from '../../client/src/hooks/useNotificationBadge';
import { useUnreadTotals } from '../../client/src/hooks/useUnreadTotals';
import { YouScreen } from './account/YouScreen';
import { MessagesScreen } from './dm/MessagesScreen';
import { InboxScreen } from './inbox/InboxScreen';
import type { TabRoutes } from './routes';
import { ChannelsScreen } from './servers/ChannelsScreen';
import { Icon, type IconName } from './ui/Icon';
import { useTheme } from './ui/theme';
import { VoiceBar } from './voice/VoiceLayer';

const Tab = createBottomTabNavigator<TabRoutes>();

const icon =
  (name: IconName) =>
  ({ color, size }: { color: string; size: number }) =>
    <Icon name={name} color={color} size={size} />;

const badge = (count: number) => (count > 0 ? formatNotificationBadge(count) : undefined);

const bar = (props: BottomTabBarProps) => (
  <>
    <VoiceBar />
    <BottomTabBar {...props} />
  </>
);

/** The four places of the app; a voice connection stays visible above them. */
export function Tabs() {
  const theme = useTheme();
  const { t } = useTranslation('common');
  const { channels, direct, notices } = useUnreadTotals();
  return (
    <Tab.Navigator
      tabBar={bar}
      screenOptions={{
        headerShown: false,
        tabBarActiveTintColor: theme.primary,
        tabBarInactiveTintColor: theme.muted,
        tabBarBadgeStyle: { backgroundColor: theme.danger, color: '#ffffff' },
      }}
    >
      <Tab.Screen
        name="Servers"
        component={ChannelsScreen}
        options={{ title: t('servers'), tabBarIcon: icon('servers'), tabBarBadge: badge(channels) }}
      />
      <Tab.Screen
        name="Messages"
        component={MessagesScreen}
        options={{
          title: t('messages'),
          tabBarIcon: icon('message'),
          tabBarBadge: badge(direct),
          tabBarButtonTestID: 'tab-messages',
        }}
      />
      <Tab.Screen
        name="Inbox"
        component={InboxScreen}
        options={{
          title: t('shellNotifications'),
          tabBarIcon: icon('bell'),
          tabBarBadge: badge(notices),
          tabBarButtonTestID: 'tab-inbox',
        }}
      />
      <Tab.Screen
        name="You"
        component={YouScreen}
        options={{
          title: t('userProfile'),
          tabBarIcon: icon('person'),
          tabBarButtonTestID: 'tab-you',
        }}
      />
    </Tab.Navigator>
  );
}
