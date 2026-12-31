import { useEffect } from 'react';
import { ScrollView } from 'react-native';
import { useTranslation } from 'react-i18next';
import type { MentionSelection } from '../../../client/src/components/chat/MentionAutocomplete';
import { useEmojiCatalog } from '../../../client/src/hooks/useEmojiCatalog';
import { useMemberStore } from '../../../client/src/stores/memberStore';
import { useRoleStore } from '../../../client/src/stores/roleStore';
import type { CustomEmojiRef } from '../../../client/src/utils/expressionTokens';
import { memberName } from '../people/names';
import { Avatar } from '../ui/Avatar';
import { Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { themed } from '../ui/theme';
import { CustomEmoji } from './Expression';

export type Trigger = { type: 'mention' | 'emoji'; start: number; query: string };
export type Suggestion =
  | { type: 'emoji'; emoji: CustomEmojiRef }
  | { type: 'mention'; mention: MentionSelection };

const MOST = 7;

/** What is being typed right before the cursor: "@ay" or ":kedi". */
export function triggerAt(before: string, mentions: boolean): Trigger | null {
  const emoji = /(^|\s):([a-z0-9_]{2,32})$/.exec(before);
  if (emoji)
    return { type: 'emoji', start: before.length - emoji[2]!.length - 1, query: emoji[2]! };
  const at = before.lastIndexOf('@');
  if (!mentions || at < 0 || (at > 0 && !/\s/.test(before[at - 1]!))) return null;
  const query = before.slice(at + 1);
  return query.includes('\n') ? null : { type: 'mention', start: at, query };
}

type Props = { trigger: Trigger; serverId?: string; onPick: (chosen: Suggestion) => void };

export function Suggestions({ trigger, ...rest }: Props) {
  return trigger.type === 'emoji' ? (
    <EmojiSuggestions {...rest} query={trigger.query} />
  ) : (
    <MentionSuggestions {...rest} query={trigger.query} />
  );
}

type ListProps = Omit<Props, 'trigger'> & { query: string };

function EmojiSuggestions({ query, serverId, onPick }: ListProps) {
  const styles = useStyles();
  const { t } = useTranslation('expressions');
  const { servers } = useEmojiCatalog(true);
  const found = [...servers]
    // The emoji of this server come first.
    .sort((a, b) => Number(b.id === serverId) - Number(a.id === serverId))
    .flatMap((server) => server.emojis)
    .filter((emoji) => emoji.name.includes(query))
    .slice(0, MOST);
  if (!found.length) return null;
  return (
    <ScrollView
      accessibilityLabel={t('emojiAutocompleteLabel')}
      keyboardShouldPersistTaps="always"
      style={styles.list}
    >
      {found.map((emoji) => (
        <Row
          key={emoji.id}
          title={`:${emoji.name}:`}
          start={<CustomEmoji emoji={emoji} size={24} still />}
          onPress={() => onPick({ type: 'emoji', emoji })}
          testID={`suggest-${emoji.name}`}
        />
      ))}
    </ScrollView>
  );
}

function MentionSuggestions({ query, serverId = '', onPick }: ListProps) {
  const styles = useStyles();
  const members = useMemberStore((s) => s.membersByServer[serverId]);
  const roles = useRoleStore((s) => s.rolesByServer[serverId]);
  useEffect(() => {
    if (!serverId) return;
    if (!useMemberStore.getState().membersByServer[serverId])
      void useMemberStore.getState().fetchMembers(serverId);
    if (!useRoleStore.getState().rolesByServer[serverId])
      void useRoleStore.getState().fetchRoles(serverId);
  }, [serverId]);
  const wanted = query.toLowerCase();
  const found = [
    ...(roles ?? [])
      .filter((role) => role.mentionable && role.name.toLowerCase().includes(wanted))
      .map((role) => ({
        id: role.id,
        name: role.name,
        title: role.name,
        type: 'role' as const,
        url: null,
      })),
    ...(members ?? [])
      .filter((member) =>
        [member.username, member.display_name, member.nickname].some((name) =>
          name?.toLowerCase().includes(wanted),
        ),
      )
      .map((member) => ({
        id: member.id,
        name: member.username,
        title: memberName(member),
        type: 'user' as const,
        url: member.avatar_url,
      })),
  ].slice(0, MOST);
  if (!found.length) return null;
  return (
    <ScrollView keyboardShouldPersistTaps="always" style={styles.list}>
      {found.map(({ id, name, title, type, url }) => (
        <Row
          key={`${type}-${id}`}
          title={title}
          detail={type === 'user' ? `@${name}` : undefined}
          start={
            type === 'user' ? <Avatar name={title} url={url} size={28} /> : <Icon name="shield" />
          }
          onPress={() => onPick({ type: 'mention', mention: { id, name, type } })}
          testID={`suggest-${name}`}
        />
      ))}
    </ScrollView>
  );
}

const useStyles = themed((theme) => ({
  list: { flexGrow: 0, maxHeight: 220, backgroundColor: theme.raised },
}));
