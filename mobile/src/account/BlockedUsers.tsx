import { useState } from 'react';
import { SectionList, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useBlockedUsers } from '../../../client/src/hooks/useBlockedUsers';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import { Avatar } from '../ui/Avatar';
import { Button, Heading, Row } from '../ui/controls';
import { themed } from '../ui/theme';
import { useTask } from './hooks';
import { ExactField, Form, Note } from './parts';
import { setPrivacy, usePrivacy } from './privacy';

type Person = { id: string; username?: string; name?: string; avatar?: string | null };

type Part = { key: string; data: Person[] };

/** Blocked people, and below them the ignored ones, of whom only the ids are kept. */
export function BlockedUsers() {
  const { t } = useTranslation('settings');
  const styles = useStyles();
  const insets = useSafeAreaInsets();
  const navigation = useNavigation();
  const { blockedUsers, isLoading } = useBlockedUsers();
  const { ignoredUsers = {} } = usePrivacy();
  const [query, setQuery] = useState('');

  const blocked = blockedUsers.map(
    (one): Person => ({
      id: one.user_id,
      username: one.username,
      name: one.display_name || one.username,
      avatar: one.avatar_url,
    }),
  );
  const ignored = Object.keys(ignoredUsers)
    .filter((id) => ignoredUsers[id] && id.toLowerCase().includes(query.trim().toLowerCase()))
    .map((id): Person => ({ id }));

  const sections: Part[] = [
    { key: 'blocked', data: blocked },
    { key: 'ignored', data: ignored },
  ];

  return (
    <SectionList
      style={styles.list}
      contentContainerStyle={{ paddingBottom: insets.bottom }}
      keyboardShouldPersistTaps="handled"
      stickySectionHeadersEnabled={false}
      sections={sections}
      keyExtractor={(person) => person.id}
      renderSectionHeader={({ section }: { section: Part }) =>
        section.key === 'blocked' ? (
          <Form>
            <Note>{t('blockedUsersDesc')}</Note>
            {isLoading && <Note>{t('loading')}</Note>}
            {!isLoading && !blocked.length && <Note>{t('noBlockedUsers')}</Note>}
          </Form>
        ) : (
          <View>
            <Heading>{t('privacyControls.ignoredUsers')}</Heading>
            <Form>
              <Note>{t('privacyControls.ignoredUsersHint')}</Note>
              <ExactField
                label={t('privacyControls.searchIgnoredUsers')}
                value={query}
                onChangeText={setQuery}
                testID="search-ignored"
              />
              {!ignored.length && <Note>{t('privacyControls.noIgnoredUsers')}</Note>}
            </Form>
          </View>
        )
      }
      renderItem={({ item, section }: { item: Person; section: Part }) => (
        <Row
          title={item.name ?? item.id}
          detail={item.username && `@${item.username}`}
          start={item.name && <Avatar name={item.name} url={item.avatar} size={40} />}
          onPress={() => navigation.navigate('Profile', { userId: item.id })}
          end={section.key === 'blocked' ? <Unblock id={item.id} /> : <Unignore id={item.id} />}
          testID={`${section.key}-${item.id}`}
        />
      )}
    />
  );
}

function Unblock({ id }: { id: string }) {
  const { t } = useTranslation('settings');
  const unblock = useBlockStore((s) => s.unblockUser);
  const [busy, run] = useTask();
  return (
    <Button
      title={t('unblock')}
      kind="plain"
      busy={busy}
      onPress={() => void run(() => unblock(id))}
      testID={`unblock-${id}`}
    />
  );
}

function Unignore({ id }: { id: string }) {
  const { t } = useTranslation('settings');
  const unignore = () =>
    setPrivacy(({ ignoredUsers }) => {
      const others = { ...ignoredUsers };
      delete others[id];
      return { ignoredUsers: others };
    });
  return (
    <Button
      title={t('privacyControls.unignore')}
      kind="plain"
      onPress={unignore}
      testID={`unignore-${id}`}
    />
  );
}

const useStyles = themed((theme) => ({
  list: { flex: 1, backgroundColor: theme.background },
}));
