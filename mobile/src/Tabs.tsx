import {
  BottomTabBar,
  createBottomTabNavigator,
  type BottomTabBarProps,
} from '@react-navigation/bottom-tabs';
import { useTranslation } from 'react-i18next';
import { useDMStore } from '../../client/src/stores/dmStore';
import { useNotificationStore } from '../../client/src/stores/notificationStore';
import { YouScreen } from './account/YouScreen';
import { MessagesScreen } from './dm/MessagesScreen';
import { InboxScreen } from './inbox/InboxScreen';
import { ChannelsScreen } from './servers/ChannelsScreen';
import { Icon, type IconName } from './ui/Icon';
import { theme } from './ui/theme';
import { VoiceBar } from './voice/VoiceLayer';

const Tab = createBottomTabNavigator();

const icon =
  (name: IconName) =>
  ({ color, size }: { color: string; size: number }) =>
    <Icon name={name} color={color} size={size} />;

const bar = (props: BottomTabBarProps) => (
  <>
    <VoiceBar />
    <BottomTabBar {...props} />
  </>
);

/** The four places of the app; a voice connection stays visible above them. */
export function Tabs() {
  const { t } = useTranslation('common');
  const direct = useDMStore((s) => s.getTotalDMUnread());
  const notices = useNotificationStore((s) => s.unreadCount);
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
        options={{ title: t('servers'), tabBarIcon: icon('servers') }}
      />
      <Tab.Screen
        name="Messages"
        component={MessagesScreen}
        options={{
          title: t('messages'),
          tabBarIcon: icon('message'),
          tabBarBadge: direct || undefined,
          tabBarButtonTestID: 'tab-messages',
        }}
      />
      <Tab.Screen
        name="Inbox"
        component={InboxScreen}
        options={{
          title: t('shellNotifications'),
          tabBarIcon: icon('bell'),
          tabBarBadge: notices || undefined,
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
