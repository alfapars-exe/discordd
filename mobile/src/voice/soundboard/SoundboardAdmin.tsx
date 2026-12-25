import { useCallback, useState } from 'react';
import { View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getSounds } from '../../../../client/src/api/soundboard';
import type { SoundboardSound } from '../../../../client/src/types';
import { Permissions } from '../../../../client/src/utils/permissions';
import { Notice, usePermission } from '../../servers/shared';
import { Button, Heading, Row } from '../../ui/controls';
import { Icon } from '../../ui/Icon';
import { space, themed } from '../../ui/theme';
import { useLoad } from '../../ui/useLoad';
import { DEFAULT_EMOJI, SoundEditor } from './SoundEditor';

/** The sounds of a server, for its settings; the call's own list knows only one server. */
export function SoundboardAdmin({ serverId }: { serverId: string }) {
  const { t } = useTranslation('soundboard');
  const styles = useStyles();
  const canManage = usePermission(serverId, Permissions.ManageSoundboard);
  const { data, loading, failed, reload, change } = useLoad(
    useCallback(() => getSounds(serverId), [serverId]),
  );
  const [editing, setEditing] = useState<SoundboardSound | 'new'>();

  if (canManage === false) return <Notice text={t('settings:noPermission')} />;
  if (editing) {
    const old = editing === 'new' ? undefined : editing;
    return (
      <SoundEditor
        serverId={serverId}
        sound={old}
        onClose={() => setEditing(undefined)}
        onSaved={(saved) =>
          change((all) =>
            old ? all.map((one) => (one.id === saved.id ? saved : one)) : [...all, saved],
          )
        }
        onDeleted={(id) => change((all) => all.filter((one) => one.id !== id))}
      />
    );
  }
  if (!data) {
    return failed ? (
      <Notice text={t('common:somethingWentWrong')} onRetry={() => void reload()} />
    ) : (
      <Notice busy={loading} />
    );
  }
  return (
    <>
      <View style={styles.add}>
        <Button title={t('addSound')} onPress={() => setEditing('new')} testID="soundboard-add" />
      </View>
      <Heading>{`${t('sounds')} · ${data.length}`}</Heading>
      {!data.length && <Notice text={`${t('noSounds')}\n${t('noSoundsDesc')}`} />}
      {data.map((sound) => (
        <Row
          key={sound.id}
          title={`${sound.emoji || DEFAULT_EMOJI} ${sound.name}`}
          detail={[
            t('entrance:seconds', { value: (sound.duration_ms / 1000).toFixed(1) }),
            sound.uploader_display_name || sound.uploader_username,
          ]
            .filter(Boolean)
            .join(' · ')}
          end={<Icon name="edit" />}
          onPress={() => setEditing(sound)}
          testID={`sound-edit-${sound.id}`}
        />
      ))}
    </>
  );
}

const useStyles = themed(() => ({ add: { padding: space[4] } }));
