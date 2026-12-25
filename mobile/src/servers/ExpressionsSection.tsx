import { useEffect, useState } from 'react';
import { Image, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useEmojiCatalog } from '../../../client/src/hooks/useEmojiCatalog';
import { useExpressionClone } from '../../../client/src/hooks/useExpressionClone';
import { useStickerCatalog } from '../../../client/src/hooks/useStickerCatalog';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useEmojiStore } from '../../../client/src/stores/emojiStore';
import { useStickerStore } from '../../../client/src/stores/stickerStore';
import type { APIResponse } from '../../../client/src/types';
import type {
  ExpressionKind,
  ServerEmoji,
  ServerSticker,
} from '../../../client/src/types/expression';
import { alreadyCloned } from '../../../client/src/utils/expressionClone';
import {
  EXPRESSION_NAME,
  isValidDisplayName,
  MAX_ANIMATED_EMOJIS,
  MAX_EMOJI_UPLOAD_BYTES,
  MAX_STATIC_EMOJIS,
  slugifyExpressionName,
} from '../../../client/src/utils/expressionTokens';
import { sniffImageKind } from '../../../client/src/utils/imageSniff';
import { Permissions } from '../../../client/src/utils/permissions';
import {
  isValidStickerDescription,
  MAX_DESCRIPTION_RUNES,
  MAX_STICKER_UPLOAD_BYTES,
  MAX_STICKERS,
  MAX_TAGS,
  parseTagInput,
} from '../../../client/src/utils/stickerTokens';
import { assetSource } from '../client/assets';
import { pickPictures } from '../client/pick';
import { Button, Field, Heading, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { space, themed } from '../ui/theme';
import { Notice, tell, usePermission } from './shared';

type Expression = ServerEmoji | ServerSticker;
type Source = { id: string; name: string; items: Expression[] };
type Texts = { display_name: string; name: string; description: string; tags: string };
const noTexts: Texts = { display_name: '', name: '', description: '', tags: '' };

const errors: Record<string, string> = {
  EXPRESSION_NAME_INVALID: 'nameInvalid',
  EXPRESSION_DISPLAY_NAME_INVALID: 'displayNameInvalid',
  EXPRESSION_NAME_TAKEN: 'nameTaken',
  EXPRESSION_LICENSE_CREATOR_ONLY: 'copyableCreatorOnly',
  EXPRESSION_DESCRIPTION_INVALID: 'descriptionInvalid',
  EXPRESSION_TAGS_INVALID: 'tagsInvalid',
  EXPRESSION_LICENSE_LOCKED: 'cloneLocked',
};
/** The text of a refused request; the namespace names the limits per kind. */
function errorKey(kind: ExpressionKind, res: APIResponse<unknown>): string {
  const [limit, size, other] =
    kind === 'emoji'
      ? ['limitReached', 'fileTooLarge', 'uploadFailed']
      : ['stickerLimitReached', 'stickerFileTooLarge', 'stickerUploadFailed'];
  if (res.code === 'EXPRESSION_LIMIT_REACHED') return limit!;
  if (res.code && errors[res.code]) return errors[res.code]!;
  if (res.status === 409) return 'nameTaken';
  return /too large/i.test(res.error ?? '') ? size! : other!;
}

/** What is wrong with the texts, as a key, before the server is asked. */
function problem(kind: ExpressionKind, texts: Texts, nameNeeded: boolean): string | null {
  if (!isValidDisplayName(texts.display_name)) return 'displayNameInvalid';
  const name = texts.name.trim();
  if ((name || nameNeeded) && !EXPRESSION_NAME.test(name)) return 'nameInvalid';
  if (kind === 'emoji') return null;
  if (!isValidStickerDescription(texts.description)) return 'descriptionInvalid';
  return parseTagInput(texts.tags) ? null : 'tagsInvalid';
}

const tagsOf = (one: Expression) => ('tags' in one ? one.tags.join(', ') : '');

export const EmojisSection = ({ serverId }: { serverId: string }) => (
  <Expressions kind="emoji" serverId={serverId} />
);
export const StickersSection = ({ serverId }: { serverId: string }) => (
  <Expressions kind="sticker" serverId={serverId} />
);

function Expressions({ kind, serverId }: { kind: ExpressionKind; serverId: string }) {
  const { t } = useTranslation('expressions');
  const canManage = !!usePermission(serverId, Permissions.ManageExpressions);
  const emojis = useEmojiStore((s) => s.byServer[serverId]);
  const stickers = useStickerStore((s) => s.byServer[serverId]);
  const emojiCatalog = useEmojiCatalog(kind === 'emoji');
  const stickerCatalog = useStickerCatalog(kind === 'sticker');
  const { status } = kind === 'emoji' ? emojiCatalog : stickerCatalog;
  const servers: Source[] =
    kind === 'emoji'
      ? emojiCatalog.servers.map((one) => ({ ...one, items: one.emojis }))
      : stickerCatalog.servers.map((one) => ({ ...one, items: one.stickers }));
  // The catalog leaves out the servers that have none.
  const list: Expression[] | undefined =
    (kind === 'emoji' ? emojis : stickers) ?? (status === 'ready' ? [] : undefined);
  const [asked, setAsked] = useState(false);
  const fetch = () =>
    (kind === 'emoji' ? useEmojiStore : useStickerStore).getState().fetchServer(serverId);
  useEffect(() => {
    void (kind === 'emoji' ? useEmojiStore : useStickerStore)
      .getState()
      .fetchServer(serverId)
      .finally(() => setAsked(true));
  }, [kind, serverId]);

  const animated = list?.filter((one) => one.animated).length ?? 0;
  const all = list?.length ?? 0;
  const count =
    kind === 'emoji'
      ? `${t('staticCount', { count: all - animated, max: MAX_STATIC_EMOJIS })} · ${t(
          'animatedCount',
          { count: animated, max: MAX_ANIMATED_EMOJIS },
        )}`
      : t('stickerCount', { count: all, max: MAX_STICKERS });
  return (
    <>
      <Heading>{count}</Heading>
      {canManage && <Upload kind={kind} serverId={serverId} />}
      {list?.map((one) => (
        <Item key={one.id} kind={kind} item={one} canManage={canManage} />
      ))}
      {list && !all && <Notice text={t(kind === 'emoji' ? 'noEmojis' : 'noStickers')} />}
      {!list &&
        (asked && status === 'error' ? (
          <Notice text={t('common:somethingWentWrong')} onRetry={() => void fetch()} />
        ) : (
          <Notice busy />
        ))}
      {canManage && (
        <Copies kind={kind} serverId={serverId} servers={servers} existing={list ?? []} />
      )}
    </>
  );
}

function TextFields({
  kind,
  texts,
  onChange,
}: {
  kind: ExpressionKind;
  texts: Texts;
  onChange: (part: Partial<Texts>) => void;
}) {
  const { t } = useTranslation('expressions');
  return (
    <>
      <Field
        label={t('displayName')}
        value={texts.display_name}
        onChangeText={(display_name) => onChange({ display_name })}
        maxLength={64}
        testID="display-name"
      />
      <Field
        label={t('shortcode')}
        value={texts.name}
        placeholder={t('shortcodeHint')}
        autoCapitalize="none"
        autoCorrect={false}
        onChangeText={(name) => onChange({ name: name.toLowerCase() })}
        maxLength={32}
        testID="shortcode"
      />
      {kind === 'sticker' && (
        <>
          <Field
            label={t('description')}
            placeholder={t('descriptionHint')}
            value={texts.description}
            onChangeText={(description) => onChange({ description })}
            maxLength={MAX_DESCRIPTION_RUNES * 2}
            testID="description"
          />
          <Field
            label={t('tags')}
            placeholder={t('tagsHint', { max: MAX_TAGS })}
            value={texts.tags}
            onChangeText={(tags) => onChange({ tags })}
            testID="tags"
          />
        </>
      )}
    </>
  );
}

function Upload({ kind, serverId }: { kind: ExpressionKind; serverId: string }) {
  const styles = useStyles();
  const { t } = useTranslation(['expressions', 'settings']);
  const [file, setFile] = useState<File>();
  const [texts, setTexts] = useState(noTexts);
  const [ownName, setOwnName] = useState(false);
  const [copyable, setCopyable] = useState(false);
  const [busy, setBusy] = useState(false);
  const uploadTitle = t(kind === 'emoji' ? 'uploadEmoji' : 'uploadSticker');

  // The shortcode follows the name until it is typed itself.
  const change = (part: Partial<Texts>) => {
    if (part.name !== undefined) setOwnName(true);
    setTexts((now) => ({
      ...now,
      ...(part.display_name !== undefined &&
        !ownName && { name: slugifyExpressionName(part.display_name) ?? '' }),
      ...part,
    }));
  };
  const choose = async () => {
    try {
      const [picked] = await pickPictures();
      if (!picked) return;
      if (picked.size > (kind === 'emoji' ? MAX_EMOJI_UPLOAD_BYTES : MAX_STICKER_UPLOAD_BYTES))
        return tell(false, '', t(kind === 'emoji' ? 'fileTooLarge' : 'stickerFileTooLarge'));
      if ((await sniffImageKind(picked)) === 'webp-animated')
        return tell(false, '', t('settings:avatarAnimatedWebpUnsupported'));
      setFile(picked);
      if (!texts.display_name)
        change({ display_name: picked.name.replace(/\.[^.]+$/, '').slice(0, 32) });
    } catch {
      tell(false, '', t('common:somethingWentWrong'));
    }
  };
  const upload = async () => {
    if (!file) return;
    const wrong = problem(kind, texts, false);
    if (wrong) return tell(false, '', t(wrong));
    const form = {
      file,
      display_name: texts.display_name.trim(),
      name: texts.name.trim() || undefined,
      copyable,
    };
    setBusy(true);
    const res =
      kind === 'emoji'
        ? await useEmojiStore.getState().createEmoji(serverId, form)
        : await useStickerStore.getState().createSticker(serverId, {
            ...form,
            description: texts.description.trim(),
            tags: parseTagInput(texts.tags) ?? [],
          });
    setBusy(false);
    if (!res.success) return tell(false, '', t(errorKey(kind, res)));
    setFile(undefined);
    setTexts(noTexts);
    setOwnName(false);
    setCopyable(false);
  };

  if (!file)
    return (
      <View style={styles.form}>
        <Button title={uploadTitle} onPress={choose} testID="choose-picture" />
      </View>
    );
  return (
    <View style={styles.form}>
      <Button title={file.name} kind="plain" onPress={choose} testID="choose-picture" />
      <TextFields kind={kind} texts={texts} onChange={change} />
      <SwitchRow
        title={t('copyable')}
        detail={t('copyableHint')}
        value={copyable}
        onChange={setCopyable}
        testID="copyable"
      />
      <Button
        title={uploadTitle}
        busy={busy}
        disabled={!texts.display_name.trim()}
        onPress={upload}
        testID="upload"
      />
      <Button
        title={t('cancel')}
        kind="plain"
        disabled={busy}
        onPress={() => setFile(undefined)}
        testID="cancel-upload"
      />
    </View>
  );
}

function Picture({ item, kind }: { item: Pick<Expression, 'url'>; kind: ExpressionKind }) {
  const size = kind === 'emoji' ? 32 : 56;
  return (
    <Image
      accessibilityIgnoresInvertColors
      resizeMode="contain"
      source={assetSource(item.url)}
      style={{ width: size, height: size }}
    />
  );
}

function Item({
  kind,
  item,
  canManage,
}: {
  kind: ExpressionKind;
  item: Expression;
  canManage: boolean;
}) {
  const styles = useStyles();
  const { t } = useTranslation('expressions');
  const confirm = useConfirm();
  const me = useAuthStore((s) => s.user?.id);
  const [texts, setTexts] = useState<Texts | null>(null);
  const [busy, setBusy] = useState(false);
  // The licence is its maker's; once that account is gone it can only be withdrawn.
  const mayLicense =
    canManage &&
    item.cloned_from === null &&
    (item.created_by === me || (item.created_by === null && item.copyable));

  const update = async (patch: {
    name?: string;
    display_name?: string;
    description?: string;
    tags?: string[];
    copyable?: boolean;
  }) => {
    setBusy(true);
    const res =
      kind === 'emoji'
        ? await useEmojiStore.getState().updateEmoji(item.server_id, item.id, patch)
        : await useStickerStore.getState().updateSticker(item.server_id, item.id, patch);
    setBusy(false);
    if (!res.success) tell(false, '', t(errorKey(kind, res)));
    return res.success;
  };
  const save = async () => {
    if (!texts) return;
    const wrong = problem(kind, texts, true);
    if (wrong) return tell(false, '', t(wrong));
    const display_name = texts.display_name.trim();
    const description = texts.description.trim();
    const patch = {
      ...(texts.name !== item.name && { name: texts.name }),
      ...(display_name !== item.display_name && { display_name }),
      ...('description' in item && description !== item.description && { description }),
      ...(kind === 'sticker' &&
        texts.tags !== tagsOf(item) && { tags: parseTagInput(texts.tags) ?? [] }),
    };
    if (!Object.keys(patch).length || (await update(patch))) setTexts(null);
  };
  const remove = async () => {
    const title = t('delete');
    const message = t(kind === 'emoji' ? 'deleteConfirm' : 'stickerDeleteConfirm', {
      name: item.name,
    });
    if (!(await confirm({ title, message, confirmLabel: title, danger: true }))) return;
    const res =
      kind === 'emoji'
        ? await useEmojiStore.getState().deleteEmoji(item.server_id, item.id)
        : await useStickerStore.getState().deleteSticker(item.server_id, item.id);
    if (!res.success) tell(false, '', t(errorKey(kind, res)));
  };

  return (
    <>
      <Row
        title={item.display_name}
        detail={`:${item.name}:`}
        start={<Picture item={item} kind={kind} />}
        end={canManage && <Icon name={texts ? 'close' : 'edit'} size={18} />}
        onPress={
          canManage
            ? () =>
                setTexts(
                  texts
                    ? null
                    : {
                        display_name: item.display_name,
                        name: item.name,
                        description: 'description' in item ? item.description : '',
                        tags: tagsOf(item),
                      },
                )
            : undefined
        }
        testID={`expression-${item.name}`}
      />
      {texts && (
        <View style={styles.form}>
          <TextFields
            kind={kind}
            texts={texts}
            onChange={(part) => setTexts((now) => now && { ...now, ...part })}
          />
          <Button title={t('save')} busy={busy} onPress={save} testID="save-expression" />
          <SwitchRow
            title={t('copyable')}
            detail={t(
              item.cloned_from !== null
                ? 'cloneLocked'
                : mayLicense
                ? 'copyableHint'
                : 'copyableCreatorOnly',
            )}
            value={item.copyable}
            disabled={!mayLicense || busy}
            onChange={(copyable) => void update({ copyable })}
            testID="item-copyable"
          />
          <Button
            title={t('delete')}
            kind="danger"
            disabled={busy}
            onPress={() => void remove()}
            testID="delete-expression"
          />
        </View>
      )}
    </>
  );
}

/** What this person's other servers let others copy. */
function Copies({
  kind,
  serverId,
  servers,
  existing,
}: {
  kind: ExpressionKind;
  serverId: string;
  servers: Source[];
  existing: Expression[];
}) {
  const { t } = useTranslation('expressions');
  const clone = useExpressionClone();
  const [pending, setPending] = useState<string>();
  const groups = servers
    .filter((one) => one.id !== serverId)
    .map((one) => ({ ...one, items: one.items.filter((i) => i.copyable && !i.cloned_from) }))
    .filter((one) => one.items.length);
  if (!groups.length) return null;
  return (
    <>
      <Heading>{t('copyFromServers')}</Heading>
      <Notice text={t('copyFromServersHint')} />
      {groups.map((group) => (
        <View key={group.id}>
          <Heading>{group.name}</Heading>
          {group.items.map((item) => {
            const done = alreadyCloned(item.id, existing);
            return (
              <Row
                key={item.id}
                title={item.display_name}
                detail={t(done ? 'copied' : 'copy')}
                start={<Picture item={item} kind={kind} />}
                end={<Icon name={done ? 'check' : 'plus'} />}
                disabled={done || !!pending}
                onPress={async () => {
                  setPending(item.id);
                  await clone(kind, serverId, item.id);
                  setPending(undefined);
                }}
                testID={`copy-${item.name}`}
              />
            );
          })}
        </View>
      ))}
    </>
  );
}

const useStyles = themed(() => ({ form: { padding: space[4], gap: space[3] } }));
