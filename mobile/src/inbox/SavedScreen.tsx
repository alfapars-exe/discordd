import { useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Segments } from '../ui/inputs';
import { themed } from '../ui/theme';
import { Reminders } from './Reminders';
import { SavedMessages } from './SavedMessages';

export function SavedScreen() {
  const styles = useStyles();
  const { t } = useTranslation('saved');
  const [view, setView] = useState<'messages' | 'reminders'>('messages');
  return (
    <View style={styles.screen}>
      <Segments
        value={view}
        onChange={setView}
        choices={[
          { value: 'messages', title: t('title') },
          { value: 'reminders', title: t('phone:inbox.reminders') },
        ]}
        testID="saved-view"
      />
      {view === 'messages' ? <SavedMessages /> : <Reminders />}
    </View>
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
}));
