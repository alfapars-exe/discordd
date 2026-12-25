import { useEffect, useMemo, useState } from 'react';
import { Pressable, SectionList, Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import type { MemberWithRoles } from '../../../client/src/types';
import { partitionMembers } from '../../../client/src/components/layout/memberGrouping';
import { useNowTick } from '../../../client/src/hooks/useNowTick';
import { useUserCosmetics } from '../../../client/src/hooks/useUserCosmetics';
import { useCosmeticsStore } from '../../../client/src/stores/cosmeticsStore';
import { useMemberStore, useMemberTimeout } from '../../../client/src/stores/memberStore';
import { lastSeenLabel } from '../../../client/src/utils/dateFormat';
import type { Routes } from '../routes';
import { Field } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { space, themed } from '../ui/theme';
import { useLoadedMembers } from './access';
import { Note, PersonRow } from './Person';
import { memberName, matches } from './names';

type Group = { id: string; title: string; data: MemberWithRoles[] };

/** The web client keeps its folded groups under the same name. */
const FOLDED = 'mqvi_members_collapsed';
function loadFolded(): string[] {
  try {
    return JSON.parse(localStorage.getItem(FOLDED) ?? '["offline"]') as string[];
  } catch {
    return ['offline'];
  }
}

export function MembersScreen() {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const { serverId } = useRoute<RouteProp<Routes, 'Members'>>().params;
  const navigation = useNavigation();
  const insets = useSafeAreaInsets();
  const { members, status, retry } = useLoadedMembers(serverId);
  const online = useMemberStore((s) => s.onlineUserIds);
  const now = useNowTick(60_000);
  const [query, setQuery] = useState('');
  const [folded, setFolded] = useState(loadFolded);
  const title = t('members');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  // Only the active server's are here already.
  useEffect(() => void useCosmeticsStore.getState().loadServer(serverId), [serverId]);

  const groups = useMemo(() => {
    const found = members.filter((member) => matches(member, query));
    const { onlineGroups, ungroupedOnline, sortedOffline } = partitionMembers(found, online);
    const all: Group[] = [
      ...onlineGroups.map(({ role, members: data }) => ({
        id: `role-${role.id}`,
        title: role.name,
        data,
      })),
      { id: 'online', title: t('online'), data: ungroupedOnline },
      { id: 'offline', title: t('offline'), data: sortedOffline },
    ];
    return all.filter(({ data }) => data.length > 0);
  }, [members, online, query, t]);

  const fold = (id: string) => {
    const next = folded.includes(id) ? folded.filter((other) => other !== id) : [...folded, id];
    setFolded(next);
    localStorage.setItem(FOLDED, JSON.stringify(next));
  };
  // Someone looked for is shown wherever they are.
  const open = (id: string) => !!query.trim() || !folded.includes(id);
  const shown = groups.map((group) => ({
    ...group,
    count: group.data.length,
    data: open(group.id) ? group.data : [],
  }));

  return (
    <View style={styles.screen}>
      <View style={styles.search}>
        <Field
          label={t('phone:people.searchMembers')}
          value={query}
          onChangeText={setQuery}
          autoCapitalize="none"
          autoCorrect={false}
          testID="member-search"
        />
      </View>
      <SectionList
        sections={shown}
        keyExtractor={(member) => member.id}
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{ paddingBottom: insets.bottom + space[4] }}
        renderSectionHeader={({ section }: { section: (typeof shown)[number] }) => (
          <Pressable
            accessibilityRole="button"
            accessibilityState={{ expanded: open(section.id) }}
            onPress={() => fold(section.id)}
            style={styles.heading}
            testID={`group-${section.id}`}
          >
            <Text numberOfLines={1} style={styles.headingText}>
              {section.title} — {section.count}
            </Text>
            <View style={open(section.id) && styles.unfolded}>
              <Icon name="forward" size={16} />
            </View>
          </Pressable>
        )}
        renderItem={({ item }) => (
          <MemberRow
            member={item}
            serverId={serverId}
            online={online.has(item.id)}
            now={now}
            onPress={() => navigation.navigate('Profile', { userId: item.id, serverId })}
          />
        )}
        ListEmptyComponent={
          status === 'error' ? (
            <Note text={t('phone:people.membersError')} onRetry={retry} />
          ) : (
            <Note text={t(members.length > 0 ? 'noResults' : 'loading')} />
          )
        }
      />
    </View>
  );
}

type RowProps = {
  member: MemberWithRoles;
  serverId: string;
  online: boolean;
  now: number;
  onPress: () => void;
};

function MemberRow({ member, serverId, online, now, onPress }: RowProps) {
  const { t, i18n } = useTranslation('common');
  const timeout = useMemberTimeout(serverId, member.id);
  const worn = useUserCosmetics(member.id, serverId);
  const seen =
    !online && member.last_seen_at
      ? lastSeenLabel(Date.parse(member.last_seen_at), now, i18n.language)
      : undefined;
  const detail = timeout ? t('timeoutActive') : seen ? t(seen.key, seen.values) : undefined;
  return (
    <PersonRow
      id={member.id}
      name={memberName(member)}
      avatarUrl={member.avatar_url}
      animatedUrl={member.avatar_animated_url}
      status={online ? member.status : 'offline'}
      detail={detail ?? member.custom_status}
      serverId={serverId}
      worn={worn}
      onPress={onPress}
      testID={`member-${member.id}`}
    />
  );
}

const useStyles = themed((theme) => ({
  screen: { flex: 1, backgroundColor: theme.background },
  search: { padding: space[4] },
  heading: {
    minHeight: theme.row(48),
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[2],
    paddingHorizontal: space[4],
    backgroundColor: theme.background,
  },
  headingText: { flex: 1, color: theme.muted, fontSize: 13, fontWeight: '700' },
  unfolded: { transform: [{ rotate: '90deg' }] },
}));
