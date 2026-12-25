import { useEffect, useState } from 'react';
import { ActivityIndicator, Image, Modal, Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import {
  isRenderableImageMime,
  sanitizeAttachmentMimeType,
} from '../../../client/src/crypto/attachmentMime';
import type { EncryptedFileMeta } from '../../../client/src/crypto/fileEncryption';
import {
  useChatContext,
  type ChatAttachment,
  type ChatMessage,
} from '../../../client/src/hooks/useChatContext';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { mimeTypeFromExtension } from '../../../client/src/utils/fileValidation';
import {
  strictestMediaMode,
  unknownMediaMode,
  type MediaPolicy,
  type MediaScope,
} from '../../../client/src/utils/mediaVisibility';
import { relationshipMediaScopes } from '../../../client/src/utils/relationshipMediaPolicy';
import { assetSource, download } from '../client/assets';
import { decryptFile } from '../client/crypto/fileEncryption';
import { pickedFile, saveFile, uriOf } from '../client/files';
import { Button, IconButton } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { radius, space, themed, useTheme } from '../ui/theme';

type Shown = {
  file: ChatAttachment;
  name: string;
  type: string;
  /** What opens an encrypted file; without it, it stays closed. */
  secret?: EncryptedFileMeta;
  encrypted: boolean;
};

function describe(message: ChatMessage, file: ChatAttachment, index: number): Shown {
  const encrypted = message.encryption_version === 1;
  const secret = encrypted ? message.e2ee_file_keys?.[file.file_key_index ?? index] : undefined;
  if (secret) {
    return {
      file,
      secret,
      encrypted,
      name: secret.filename,
      type: sanitizeAttachmentMimeType(secret.mimeType),
    };
  }
  const known = file.mime_type !== 'application/octet-stream' && file.mime_type;
  const type = known || mimeTypeFromExtension(file.filename) || 'application/octet-stream';
  return { file, encrypted, name: file.filename, type };
}

/** The files of a message. Pictures of others wait for a tap where the settings say so. */
export function Attachments({ message }: { message: ChatMessage }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const mode = useMediaMode(message.user_id);
  const [revealed, setRevealed] = useState(false);
  const files = (message.attachments ?? []).map((file, index) => describe(message, file, index));
  const preparing = (message.attachment_states ?? []).filter((state) => state.status !== 'ready');
  const visual = files.some(({ type }) => /^(image|video)\//.test(type));
  const hidden = visual && mode !== 'show' && !(mode === 'blur' && revealed);

  return (
    <>
      {hidden ? (
        <View style={styles.card}>
          <Text style={styles.note}>
            {t(mode === 'block' ? 'mediaSafetyBlocked' : 'mediaSafetyUnknown')}
          </Text>
          {mode === 'blur' && (
            <Button
              kind="plain"
              title={t('mediaSafetyReveal')}
              onPress={() => setRevealed(true)}
              testID="reveal-media"
            />
          )}
        </View>
      ) : (
        files.map((shown) => <Attachment key={shown.file.id} {...shown} />)
      )}
      {preparing.map((state) => (
        <View key={`preparing-${state.index}`} style={styles.card}>
          <Text style={styles.name}>
            {message.e2ee_file_keys?.[state.index]?.filename ?? state.filename}
          </Text>
          <Text style={styles.note}>
            {t(state.status === 'preparing' ? 'attachmentPreparing' : 'attachmentFailed')}
          </Text>
        </View>
      ))}
    </>
  );
}

/** Nothing looks at pictures on the phone, so all count as unclassified. */
function useMediaMode(authorId: string) {
  const { mode } = useChatContext();
  const privacy = usePreferencesStore((s) =>
    s.get<{ sensitiveMedia?: MediaPolicy; disturbingMedia?: MediaPolicy }>('privacy'),
  );
  const userId = useAuthStore((s) => s.user?.id);
  const { ownerId, authGeneration, friendsStatus, friends } = useFriendStore();
  if (authorId === userId) return 'show';
  const scopes: MediaScope[] =
    mode === 'dm'
      ? relationshipMediaScopes(authorId, userId, getAuthGeneration(), {
          ownerId,
          authGeneration,
          friendsStatus,
          friends,
        })
      : ['channels'];
  return strictestMediaMode(scopes.map((scope) => unknownMediaMode(privacy, scope)));
}

function Attachment(shown: Shown) {
  if (shown.encrypted && !shown.secret) return <Locked name={shown.name} />;
  return isRenderableImageMime(shown.type) ? <Picture {...shown} /> : <Card {...shown} />;
}

function Locked({ name }: { name: string }) {
  const styles = useStyles();
  const { t } = useTranslation('e2ee');
  return (
    <View style={[styles.card, styles.line]}>
      <Icon name="lock" />
      <View style={styles.grow}>
        <Text style={styles.name}>{name}</Text>
        <Text style={styles.note}>{t('e2eeKeyMissing')}</Text>
      </View>
    </View>
  );
}

/** Downloads the file, opened if it was encrypted. */
async function fetchFile({ file, name, type, secret }: Shown): Promise<File> {
  if (secret) return decryptFile(file.file_url, secret);
  const path = await download(file.file_url, name);
  return pickedFile(uriOf(path), { name, type, size: file.file_size ?? 0 });
}

function Picture(shown: Shown) {
  const styles = useStyles();
  const { t } = useTranslation(['e2ee', 'chat']);
  const { file, secret, name } = shown;
  const [opened, setOpened] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [large, setLarge] = useState(false);

  useEffect(() => {
    if (!secret) return undefined;
    let wanted = true;
    decryptFile(file.file_url, secret).then(
      (result) => wanted && setOpened(URL.createObjectURL(result)),
      () => wanted && setFailed(true),
    );
    return () => {
      wanted = false;
    };
  }, [file.file_url, secret]);

  if (failed)
    return secret ? <Card {...shown} note={t('e2ee:fileDecryptFailed')} /> : <Card {...shown} />;
  const source = secret ? opened && { uri: opened } : assetSource(file.file_url);
  if (!source) return <Card {...shown} note={t('e2ee:decryptingFile')} />;
  return (
    <>
      <Pressable
        accessibilityRole="imagebutton"
        accessibilityLabel={name}
        onPress={() => setLarge(true)}
        testID={`picture-${name}`}
      >
        <Image
          accessibilityIgnoresInvertColors
          source={source}
          resizeMode="contain"
          style={styles.picture}
          onError={() => setFailed(true)}
        />
      </Pressable>
      {large && <Viewer {...shown} source={source} onClose={() => setLarge(false)} />}
    </>
  );
}

function Viewer({ source, onClose, ...shown }: Shown & { source: object; onClose: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation(['common', 'chat']);
  const insets = useSafeAreaInsets();
  const { save, busy } = useSave(shown);
  return (
    <Modal visible transparent animationType="fade" onRequestClose={onClose}>
      <View style={[styles.viewer, { paddingTop: insets.top, paddingBottom: insets.bottom }]}>
        <View style={styles.line}>
          <IconButton icon="close" label={t('common:close')} onPress={onClose} />
          <Text numberOfLines={1} style={[styles.name, styles.grow]}>
            {shown.name}
          </Text>
          <Button kind="plain" title={t('chat:lightboxDownload')} busy={busy} onPress={save} />
        </View>
        <Image
          accessibilityLabel={shown.name}
          accessibilityIgnoresInvertColors
          source={source}
          resizeMode="contain"
          style={styles.grow}
        />
      </View>
    </Modal>
  );
}

function useSave(shown: Shown) {
  const { t } = useTranslation(['e2ee', 'common']);
  const [busy, setBusy] = useState(false);
  const save = async () => {
    setBusy(true);
    const { addToast } = useToastStore.getState();
    try {
      await saveFile(await fetchFile(shown), shown.name);
      addToast('success', shown.name);
    } catch {
      addToast('error', t(shown.secret ? 'e2ee:fileDecryptFailed' : 'common:somethingWentWrong'));
    }
    setBusy(false);
  };
  return { busy, save: () => void save() };
}

function Card({ note, ...shown }: Shown & { note?: string }) {
  const styles = useStyles();
  const theme = useTheme();
  const { busy, save } = useSave(shown);
  const size = shown.file.file_size;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={shown.name}
      accessibilityState={{ busy }}
      disabled={busy}
      onPress={save}
      style={[styles.card, styles.line]}
      testID={`file-${shown.name}`}
    >
      {busy ? <ActivityIndicator color={theme.primary} /> : <Icon name="attach" />}
      <View style={styles.grow}>
        <Text style={styles.name}>{shown.name}</Text>
        {!!(note || size) && <Text style={styles.note}>{note ?? readableSize(size!)}</Text>}
      </View>
    </Pressable>
  );
}

export function readableSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

const useStyles = themed((theme) => ({
  card: {
    marginTop: space[2],
    padding: space[3],
    gap: space[2],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  line: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
  grow: { flex: 1 },
  name: { color: theme.title, fontSize: 15 },
  note: { color: theme.muted, fontSize: 13 },
  picture: {
    width: 260,
    height: 200,
    marginTop: space[2],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  viewer: { flex: 1, backgroundColor: 'rgba(0,0,0,0.95)' },
}));
