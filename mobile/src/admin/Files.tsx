import { useState } from 'react';
import { Image, Modal, Pressable, Text, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useTranslation } from 'react-i18next';
import { isRenderableImageMime } from '../../../client/src/crypto/attachmentMime';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { assetSource, download } from '../client/assets';
import { pickedFile, saveFile, uriOf } from '../client/files';
import { Button, IconButton } from '../ui/controls';
import { space, themed } from '../ui/theme';

type AdminFile = {
  id: string;
  filename: string;
  file_url: string;
  file_size?: number | null;
  mime_type?: string | null;
};

/** What someone attached to a report or to feedback. */
export function Files({ files }: { files: AdminFile[] }) {
  return files.map((file) => <OneFile key={file.id} file={file} />);
}

function OneFile({ file }: { file: AdminFile }) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const insets = useSafeAreaInsets();
  const [large, setLarge] = useState(false);
  const [broken, setBroken] = useState(false);
  const [busy, setBusy] = useState(false);
  const { filename: name, file_url: url } = file;
  const type = file.mime_type ?? 'application/octet-stream';

  const save = async () => {
    setBusy(true);
    try {
      const path = await download(url, name);
      await saveFile(pickedFile(uriOf(path), { name, type, size: file.file_size ?? 0 }), name);
      setLarge(false);
      useToastStore.getState().addToast('success', name);
    } catch {
      setLarge(false);
      useToastStore.getState().addToast('error', t('errors:unknown'));
    }
    setBusy(false);
  };

  const saveButton = (
    <Button
      title={t('lightboxDownload')}
      kind="plain"
      busy={busy}
      onPress={() => void save()}
      testID={`save-${name}`}
    />
  );
  return (
    <View style={styles.file}>
      {isRenderableImageMime(type) && !broken && (
        <Pressable
          accessibilityRole="imagebutton"
          accessibilityLabel={name}
          onPress={() => setLarge(true)}
          testID={`picture-${name}`}
        >
          <Image
            accessibilityIgnoresInvertColors
            source={assetSource(url)}
            resizeMode="contain"
            onError={() => setBroken(true)}
            style={styles.picture}
          />
        </Pressable>
      )}
      <Text style={styles.name}>{name}</Text>
      {saveButton}
      <Modal
        visible={large}
        transparent
        animationType="fade"
        onRequestClose={() => setLarge(false)}
      >
        <View style={[styles.viewer, { paddingTop: insets.top, paddingBottom: insets.bottom }]}>
          <View style={styles.bar}>
            <IconButton icon="close" label={t('common:close')} onPress={() => setLarge(false)} />
            {saveButton}
          </View>
          <Image
            accessibilityLabel={name}
            accessibilityIgnoresInvertColors
            source={assetSource(url)}
            resizeMode="contain"
            style={styles.whole}
          />
        </View>
      </Modal>
    </View>
  );
}

const useStyles = themed((theme) => ({
  file: { paddingHorizontal: space[4], paddingVertical: space[2], gap: space[2] },
  picture: { height: 220, backgroundColor: theme.field },
  name: { color: theme.text },
  viewer: { flex: 1, backgroundColor: theme.background },
  bar: { flexDirection: 'row', justifyContent: 'space-between', paddingRight: space[2] },
  whole: { flex: 1 },
}));
