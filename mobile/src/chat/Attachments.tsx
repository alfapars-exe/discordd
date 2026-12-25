import { useCallback, useEffect, useState } from 'react';
import { ActivityIndicator, Image, Pressable, Text, View } from 'react-native';
import BlobUtil from 'react-native-blob-util';
import Video from 'react-native-video';
import { useTranslation } from 'react-i18next';
import {
  isRenderableImageMime,
  sanitizeAttachmentMimeType,
} from '../../../client/src/crypto/attachmentMime';
import type { EncryptedFileMeta } from '../../../client/src/crypto/fileEncryption';
import type { ChatAttachment, ChatMessage } from '../../../client/src/hooks/useChatContext';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { mimeTypeFromExtension } from '../../../client/src/utils/fileValidation';
import { formatFullDateTime } from '../../../client/src/utils/dateFormat';
import { groupAttachmentKeyIndex } from '../../../client/src/utils/groupAttachmentKeys';
import { assetSource, download } from '../client/assets';
import { decryptFile } from '../client/crypto/fileEncryption';
import { pathOfFile, pickedFile, saveFile, uriOf } from '../client/files';
import { memberName } from '../people/names';
import { Icon } from '../ui/Icon';
import { radius, space, themed, useTheme } from '../ui/theme';
import { StillGif } from './Expression';
import { useLook } from './look';
import { Viewer, type ViewerPicture } from './Viewer';

export type Shown = {
  file: ChatAttachment;
  name: string;
  type: string;
  /** What opens an encrypted file; without it, it stays closed. */
  secret?: EncryptedFileMeta;
  encrypted: boolean;
};

export function describe(message: ChatMessage, file: ChatAttachment, index: number): Shown {
  const encrypted = message.encryption_version === 1;
  const secret = encrypted
    ? message.e2ee_file_keys?.[groupAttachmentKeyIndex(file, index) ?? -1]
    : undefined;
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

/** What its sender calls a picture or a video waits for the reader's media settings. */
export const isVisual = ({ type, secret }: Shown) =>
  /^(image|video)\//.test(secret?.mimeType ?? type);

type Props = {
  message: ChatMessage;
  /** The ones to show; the viewer goes through these and no others. */
  files: Shown[];
  onForward?: () => void;
  onLongPress?: () => void;
};

export function Attachments({ message, files, onForward, onLongPress }: Props) {
  const { t, i18n } = useTranslation(['chat', 'e2ee', 'common']);
  const [large, setLarge] = useState<string>();
  const pictures = files.filter(isPicture);
  const start = pictures.findIndex(({ file }) => file.id === large);

  return (
    <>
      {files.map((shown) => (
        <Attachment
          key={shown.file.id}
          shown={shown}
          onOpen={() => setLarge(shown.file.id)}
          onLongPress={onLongPress}
        />
      ))}
      {start >= 0 && (
        <Viewer
          pictures={pictures.map((shown) => inViewer(shown, t))}
          start={start}
          detail={`${memberName(message.author)} · ${formatFullDateTime(
            message.created_at,
            i18n.language,
          )}`}
          onForward={onForward}
          onClose={() => setLarge(undefined)}
        />
      )}
    </>
  );
}

/** Files the server has not finished with, or could not. */
export function Preparing({ message }: { message: ChatMessage }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  return (message.attachment_states ?? [])
    .filter((state) => state.status !== 'ready')
    .map((state) => (
      <View key={`preparing-${state.index}`} style={styles.card}>
        <Text style={styles.name}>
          {message.e2ee_file_keys?.[state.index]?.filename ?? state.filename}
        </Text>
        <Text style={styles.note}>
          {t(state.status === 'preparing' ? 'attachmentPreparing' : 'attachmentFailed')}
        </Text>
      </View>
    ));
}

const isPicture = ({ encrypted, secret, type }: Shown) =>
  (!encrypted || !!secret) && isRenderableImageMime(type);

const opened = async ({ file, secret }: Shown) => ({
  uri: URL.createObjectURL(await decryptFile(file.file_url, secret!)),
});

const isGif = ({ type }: Shown) => type === 'image/gif';

const inViewer = (shown: Shown, t: Translate): ViewerPicture => ({
  key: shown.file.id,
  name: shown.name,
  save: () => void save(shown, t),
  original: () => void openOriginal(shown, t),
  moves: isGif(shown),
  ...(shown.secret
    ? { open: () => opened(shown), release: ({ uri }) => uri && URL.revokeObjectURL(uri) }
    : { source: assetSource(shown.file.file_url) }),
});

type One = { shown: Shown; onOpen: () => void; onLongPress?: () => void };

function Attachment({ shown, onOpen, onLongPress }: One) {
  if (shown.encrypted && !shown.secret) return <Locked name={shown.name} />;
  if (isPicture(shown)) return <Picture shown={shown} onOpen={onOpen} onLongPress={onLongPress} />;
  if (/^(video|audio)\//.test(shown.type)) return <Playable shown={shown} />;
  return <Card shown={shown} />;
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
export async function fetchFile({
  file,
  name,
  type,
  secret,
}: Pick<Shown, 'file' | 'name' | 'type' | 'secret'>): Promise<File> {
  if (secret) return decryptFile(file.file_url, secret);
  const path = await download(file.file_url, name);
  return pickedFile(uriOf(path), { name, type, size: file.file_size ?? 0 });
}

function Picture({ shown, onOpen, onLongPress }: One) {
  const styles = useStyles();
  const { t } = useTranslation('e2ee');
  const { showImageDescriptions, playsGifs } = useLook();
  const [started, setStarted] = useState(false);
  const { file, secret, name } = shown;
  const [own, setOwn] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [ratio, setRatio] = useState(4 / 3);

  useEffect(() => {
    if (!secret) return undefined;
    let wanted = true;
    let uri: string | undefined;
    decryptFile(file.file_url, secret).then(
      (result) => {
        if (!wanted) return;
        uri = URL.createObjectURL(result);
        setOwn(uri);
      },
      () => wanted && setFailed(true),
    );
    return () => {
      wanted = false;
      if (uri) URL.revokeObjectURL(uri);
    };
  }, [file.file_url, secret]);

  if (failed) return <Card shown={shown} note={secret && t('fileDecryptFailed')} />;
  const source = secret ? own && { uri: own } : assetSource(file.file_url);
  if (!source) return <Card shown={shown} note={t('decryptingFile')} />;
  const waits = isGif(shown) && !playsGifs && !started;
  return (
    <>
      {waits ? (
        <StillGif
          name={name}
          onPress={() => setStarted(true)}
          onLongPress={onLongPress}
          style={styles.picture}
        />
      ) : (
        <Pressable
          accessibilityRole="imagebutton"
          accessibilityLabel={name}
          onPress={onOpen}
          onLongPress={onLongPress}
          testID={`picture-${name}`}
        >
          <Image
            accessibilityIgnoresInvertColors
            source={source}
            resizeMode="contain"
            style={[styles.picture, { aspectRatio: ratio }]}
            onLoad={({ nativeEvent }) => {
              const { width, height } = nativeEvent.source ?? {};
              if (width && height) setRatio(Math.min(3, Math.max(0.6, width / height)));
            }}
            onError={() => setFailed(true)}
          />
        </Pressable>
      )}
      {showImageDescriptions && <Text style={styles.note}>{name}</Text>}
    </>
  );
}

/** A video or a sound. An encrypted one is decrypted into the app's own cache first. */
function Playable({ shown }: { shown: Shown }) {
  const styles = useStyles();
  const { t } = useTranslation(['e2ee', 'common']);
  const [source, setSource] = useState<{ uri: string; headers?: Record<string, string> }>();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const open = async () => {
    if (!shown.secret) return setSource(assetSource(shown.file.file_url));
    setBusy(true);
    try {
      const file = await decryptFile(shown.file.file_url, shown.secret);
      setSource({ uri: uriOf(await pathOfFile(file)) });
    } catch {
      setFailed(true);
    }
    setBusy(false);
  };
  if (failed)
    return (
      <Card
        shown={shown}
        note={t(shown.secret ? 'e2ee:fileDecryptFailed' : 'common:somethingWentWrong')}
      />
    );
  return (
    <>
      {source && (
        <Video
          source={source}
          controls
          resizeMode="contain"
          onError={() => setFailed(true)}
          style={shown.type.startsWith('audio/') ? styles.sound : styles.video}
          testID={`player-${shown.name}`}
        />
      )}
      <Card
        shown={shown}
        busy={busy}
        note={busy ? t('e2ee:decryptingFile') : undefined}
        onPlay={source ? undefined : () => void open()}
      />
    </>
  );
}

type Translate = (key: string) => string;

const failure = ({ secret }: Shown, t: Translate) =>
  useToastStore
    .getState()
    .addToast('error', t(secret ? 'e2ee:fileDecryptFailed' : 'common:somethingWentWrong'));

async function save(shown: Shown, t: Translate) {
  try {
    await saveFile(await fetchFile(shown), shown.name);
    useToastStore.getState().addToast('success', shown.name);
  } catch {
    failure(shown, t);
  }
}

/** Shows the file itself, decrypted if need be, in the phone's own viewer: the web's new tab. */
async function openOriginal(shown: Shown, t: Translate) {
  let path: string;
  try {
    path = await pathOfFile(await fetchFile(shown));
  } catch {
    return failure(shown, t);
  }
  await BlobUtil.open
    .file(path, { mime: shown.type })
    .catch(() => useToastStore.getState().addToast('error', t('common:somethingWentWrong')));
}

function Card({
  shown,
  note,
  busy: opening,
  onPlay,
}: {
  shown: Shown;
  note?: string;
  busy?: boolean;
  /** Plays instead of saving. */
  onPlay?: () => void;
}) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['e2ee', 'common']);
  const [saving, setSaving] = useState(false);
  const busy = saving || !!opening;
  const size = shown.file.file_size;
  const keep = useCallback(async () => {
    setSaving(true);
    await save(shown, t);
    setSaving(false);
  }, [shown, t]);
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={shown.name}
      accessibilityState={{ busy }}
      disabled={busy}
      onPress={onPlay ?? (() => void keep())}
      style={[styles.card, styles.line]}
      testID={onPlay ? `play-${shown.name}` : `file-${shown.name}`}
    >
      {busy ? (
        <ActivityIndicator color={theme.primary} />
      ) : (
        <Icon name={onPlay ? 'play' : 'attach'} />
      )}
      <View style={styles.grow}>
        <Text style={styles.name}>{shown.name}</Text>
        {!!(note || size) && <Text style={styles.note}>{note || readableSize(size!)}</Text>}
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
    maxHeight: 340,
    marginTop: space[2],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  video: { width: 260, height: 180, marginTop: space[2], backgroundColor: theme.background },
  sound: { height: 72, marginTop: space[2], backgroundColor: theme.field },
}));
