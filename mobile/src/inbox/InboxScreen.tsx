import { useEffect, useState } from 'react';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useUIStore, type Destination } from '../../../client/src/stores/uiStore';
import { IconButton } from '../ui/controls';
import { Segments } from '../ui/inputs';
import { TabScreen } from '../ui/Screen';
import { Conversations } from './Conversations';
import { Notifications } from './Notifications';
import { Spam } from './Spam';

const views = { notifications: Notifications, inbox: Conversations, spam: Spam };
type View = keyof typeof views;

/** Shared code opens the inbox or the notifications; both live here. */
const asked = ({ type }: Destination): View | undefined =>
  type === 'inbox' || type === 'notifications' ? type : undefined;

export function InboxScreen() {
  const { t } = useTranslation('inbox');
  const navigation = useNavigation();
  const [view, setView] = useState<View>(
    () => asked(useUIStore.getState().destination) ?? 'notifications',
  );
  useEffect(
    () =>
      useUIStore.subscribe((now, before) => {
        const next = asked(now.destination);
        if (next && now.navigationRevision !== before.navigationRevision) setView(next);
      }),
    [],
  );
  const Shown = views[view];
  return (
    <TabScreen
      title={t('common:shellNotifications')}
      actions={
        <IconButton
          icon="bookmark"
          label={t('saved:title')}
          onPress={() => navigation.navigate('Saved')}
          testID="open-saved"
        />
      }
    >
      <Segments
        value={view}
        onChange={setView}
        choices={[
          { value: 'notifications', title: t('notifications') },
          { value: 'inbox', title: t('inbox') },
          { value: 'spam', title: t('spam') },
        ]}
        testID="inbox-view"
      />
      <Shown />
    </TabScreen>
  );
}
