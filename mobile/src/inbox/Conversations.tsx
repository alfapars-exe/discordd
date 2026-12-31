import { Pressable, SectionList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useInboxDMs, type InboxDMRow } from '../../../client/src/hooks/useInboxDMs';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { Avatar } from '../ui/Avatar';
import { Badge, Heading } from '../ui/controls';
import { space, themed } from '../ui/theme';
import { ListState } from '../ui/ListState';
import { Preview } from './Preview';

/** Message requests first, then the direct conversations, the latest first. */
export function Conversations() {
  const { t } = useTranslation('inbox');
  const { requests, conversations, openDM } = useInboxDMs();
  const loading = useDMStore((s) => s.isLoading);
  const sections: { title: string; data: InboxDMRow[] }[] = [
    { title: `${t('messageRequests')} (${requests.length})`, data: requests },
    { title: '', data: conversations },
  ].filter((section) => section.data.length > 0);
  return (
    <SectionList
      sections={sections}
      keyExtractor={(row) => row.dm.id}
      stickySectionHeadersEnabled={false}
      ListEmptyComponent={<ListState loading={loading} empty={t('empty')} />}
      renderSectionHeader={({ section }: { section: { title: string } }) =>
        section.title ? <Heading>{section.title}</Heading> : null
      }
      renderItem={({ item }) => <Conversation row={item} onOpen={openDM} />}
    />
  );
}

function Conversation({ row, onOpen }: { row: InboxDMRow; onOpen: (row: InboxDMRow) => void }) {
  const styles = useStyles();
  const { t } = useTranslation('inbox');
  const { dm, name, preview, isOwn, unread } = row;
  const last = dm.last_message;
  return (
    <Pressable
      accessibilityRole="button"
      onPress={() => onOpen(row)}
      style={({ pressed }) => [styles.row, pressed && styles.pressed, dm.is_muted && styles.quiet]}
      testID={`inbox-${dm.id}`}
    >
      <Avatar name={name} url={dm.other_user.avatar_url} size={40} />
      <View style={styles.grow}>
        <Text numberOfLines={1} style={[styles.name, unread > 0 && styles.unread]}>
          {name}
        </Text>
        <Preview
          kind="dm"
          message={{ id: last?.id ?? '', user_id: last?.user_id ?? '', content: preview }}
          text={preview}
          before={isOwn && preview ? `${t('youPrefix')} ` : ''}
          numberOfLines={1}
          style={styles.preview}
        />
      </View>
      <Badge count={unread} />
    </Pressable>
  );
}

const useStyles = themed((theme) => ({
  row: {
    minHeight: theme.row(60),
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[3],
    paddingHorizontal: space[4],
    paddingVertical: space[2],
  },
  pressed: { backgroundColor: theme.field },
  quiet: { opacity: 0.6 },
  grow: { flex: 1 },
  name: { color: theme.text, fontSize: 16 },
  unread: { color: theme.title, fontWeight: '700' },
  preview: { color: theme.muted, fontSize: 13 },
}));
