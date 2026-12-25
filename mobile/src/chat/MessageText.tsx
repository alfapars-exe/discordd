import { Fragment, useMemo, useState, type ReactNode } from 'react';
import { ScrollView, Text } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useChatContext } from '../../../client/src/hooks/useChatContext';
import { useRoleStore } from '../../../client/src/stores/roleStore';
import {
  parseCustomEmojiToken,
  SPOILER_PLACEHOLDER,
} from '../../../client/src/utils/expressionTokens';
import { parseMarkdownLite, type MdNode } from '../../../client/src/utils/markdownLite';
import {
  getHighestRoleColor,
  INVITE_REGEX,
  isJumboEmojiMessage,
  KLIPY_REGEX,
  TOKEN_REGEX,
  URL_ATOM,
} from '../../../client/src/utils/messagePatterns';
import { parseStickerToken } from '../../../client/src/utils/stickerTokens';
import { memberName } from '../people/names';
import { radius, space, themed, useTheme } from '../ui/theme';
import { InviteCard } from './Cards';
import { CustomEmoji, Gif, Sticker } from './Expression';
import { useOpenLink } from './links';
import { useLook } from './look';

type Props = {
  text: string;
  /** Pictures inside the text may be drawn. */
  pictures: boolean;
  /** Set behind the words: "(edited)". */
  after?: ReactNode;
  onLongPress: () => void;
};

/** The words of a message with its links, mentions, emoji and emphasis. */
export function MessageText({ text, pictures, after, onLongPress }: Props) {
  const styles = useStyles();
  const look = useLook();
  const blocks = useMemo(() => split(parseMarkdownLite(text, TOKEN_REGEX)), [text]);
  const gif = KLIPY_REGEX.test(text.trim()) ? text.trim() : null;
  const sticker = parseStickerToken(text.trim());
  if (pictures && gif)
    return (
      <>
        <Gif url={gif} onLongPress={onLongPress} />
        {after && <Text>{after}</Text>}
      </>
    );
  if (sticker && pictures)
    return (
      <>
        <Sticker sticker={sticker} onLongPress={onLongPress} />
        {after && <Text>{after}</Text>}
      </>
    );
  if (sticker)
    return (
      <Text style={[styles.text, look.text]}>
        {`:${sticker.name}:`}
        {after}
      </Text>
    );
  const large = isJumboEmojiMessage(text.trim());
  const emojiSize = look.size * (large ? 3 : 1.4);
  return (
    <>
      {blocks.map((block, index) => {
        const last = index === blocks.length - 1;
        if (!Array.isArray(block)) {
          return (
            <Fragment key={index}>
              {block.type === 'codeBlock' ? (
                <ScrollView horizontal style={styles.block} testID="code-block">
                  <Text selectable style={[styles.code, look.text]}>
                    {block.value}
                  </Text>
                </ScrollView>
              ) : (
                <InviteCard code={INVITE_REGEX.exec(block.value)![1]!} />
              )}
              {last && after && <Text>{after}</Text>}
            </Fragment>
          );
        }
        return (
          <Text
            key={index}
            style={[styles.text, look.text, large && { lineHeight: emojiSize * 1.2 }]}
          >
            <Nodes
              nodes={block}
              pictures={pictures}
              emojiSize={emojiSize}
              onLongPress={onLongPress}
            />
            {last && after}
          </Text>
        );
      })}
      {!blocks.length && after && <Text>{after}</Text>}
    </>
  );
}

type Block = MdNode[] | Extract<MdNode, { type: 'codeBlock' | 'atom' }>;

/** Code blocks and invites stand on their own between the lines. */
function split(nodes: MdNode[]): Block[] {
  const blocks: Block[] = [];
  for (const node of nodes) {
    if (node.type === 'codeBlock' || (node.type === 'atom' && INVITE_REGEX.test(node.value))) {
      blocks.push(node);
      continue;
    }
    const last = blocks.at(-1);
    if (Array.isArray(last)) last.push(node);
    else if (node.type !== 'text' || node.value.trim()) blocks.push([node]);
  }
  return blocks;
}

type Inline = Pick<Props, 'pictures' | 'onLongPress'> & { emojiSize: number };

function Nodes({ nodes, ...inline }: Inline & { nodes: MdNode[] }) {
  const styles = useStyles();
  return nodes.map((node, index) => {
    switch (node.type) {
      case 'text':
        return <Fragment key={index}>{node.value}</Fragment>;
      case 'atom':
        return <Atom key={index} value={node.value} {...inline} />;
      case 'code':
      case 'codeBlock':
        return (
          <Text key={index} style={styles.code}>
            {node.value}
          </Text>
        );
      case 'spoiler':
        return <Spoiler key={index} nodes={node.children} {...inline} />;
      default:
        return (
          <Text key={index} style={node.type === 'strong' ? styles.strong : styles.em}>
            <Nodes nodes={node.children} {...inline} />
          </Text>
        );
    }
  });
}

function Spoiler({ nodes, ...inline }: Inline & { nodes: MdNode[] }) {
  const styles = useStyles();
  const { t } = useTranslation('expressions');
  const [open, setOpen] = useState(false);
  if (open)
    return (
      <Text style={styles.opened}>
        <Nodes nodes={nodes} {...inline} />
      </Text>
    );
  return (
    <Text
      accessibilityRole="button"
      accessibilityLabel={t('spoilerReveal')}
      onPress={() => setOpen(true)}
      onLongPress={inline.onLongPress}
      style={styles.spoiler}
      testID="spoiler"
    >
      {SPOILER_PLACEHOLDER}
    </Text>
  );
}

function Atom({ value, pictures, emojiSize, onLongPress }: Inline & { value: string }) {
  const styles = useStyles();
  const theme = useTheme();
  const look = useLook();
  const openLink = useOpenLink();
  const navigation = useNavigation();
  const { members, serverId } = useChatContext();
  const roles = useRoleStore((s) => s.getRolesForServer(serverId ?? ''));

  const emoji = parseCustomEmojiToken(value);
  if (emoji) return <CustomEmoji emoji={emoji} size={emojiSize} shown={pictures} />;

  if (URL_ATOM.test(value)) {
    return (
      <Text
        accessibilityRole="link"
        onPress={() => openLink(value)}
        onLongPress={onLongPress}
        style={[styles.link, look.alwaysUnderlineLinks && styles.underlined]}
      >
        {value}
      </Text>
    );
  }

  const [, roleMark, id] = /^<@(&?)([a-z0-9]+)>$/i.exec(value) ?? [];
  const word = value.slice(1).toLowerCase();
  const role = id ? roleMark && roles.find((one) => one.id === id) : roles.find(named(word));
  const member = id
    ? !roleMark && members.find((one) => one.id === id)
    : !role && members.find((one) => one.username.toLowerCase() === word);
  if (!id && !role && !member) return value;
  const own = role ? role.color : member ? getHighestRoleColor(member) : undefined;
  const color = look.roleColorMode === 'names' ? look.color(own) : undefined;
  const name = role
    ? role.name
    : member
    ? memberName(member)
    : roleMark
    ? 'unknown-role'
    : 'unknown-user';
  return (
    <Text
      onPress={
        member ? () => navigation.navigate('Profile', { userId: member.id, serverId }) : undefined
      }
      onLongPress={onLongPress}
      style={[styles.mention, { color: color || theme.primary }]}
    >
      @{name}
    </Text>
  );
}

const named = (word: string) => (role: { name: string }) => role.name.toLowerCase() === word;

const useStyles = themed((theme) => ({
  text: { color: theme.text },
  strong: { fontWeight: '700' },
  em: { fontStyle: 'italic' },
  code: { fontFamily: 'monospace', color: theme.title, backgroundColor: theme.field },
  block: {
    flexGrow: 0,
    marginVertical: space[1],
    padding: space[3],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  spoiler: { color: theme.muted, backgroundColor: theme.muted },
  opened: { backgroundColor: theme.field },
  link: { color: theme.primary },
  underlined: { textDecorationLine: 'underline' },
  mention: { fontWeight: '600', backgroundColor: theme.selected },
}));
