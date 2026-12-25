import type { ReactNode } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useBlockStore } from '../../../client/src/stores/blockStore';
import {
  gameActivityKey,
  useGameActivityStore,
} from '../../../client/src/stores/gameActivityStore';
import { usePresenceStore } from '../../../client/src/stores/presenceStore';
import type { CosmeticSlots } from '../../../client/src/types/cosmetics';
import { FramedAvatar, Nameplate } from '../account/cosmetics/art';
import { Button, Row } from '../ui/controls';
import { space, themed, useTheme } from '../ui/theme';

/** The game someone shares: with one server, or with their friends where none is given. */
export function useGame(userId: string, serverId?: string) {
  const owner = useAuthStore((s) => s.user?.id);
  const hidden = useBlockStore((s) => s.blockedUserIds.includes(userId));
  const offline = usePresenceStore((s) => s.statusByUserId[userId] === 'offline');
  const game = useGameActivityStore((s) =>
    s.ownerId === owner && s.authGeneration === getAuthGeneration()
      ? s.entries[gameActivityKey(userId, serverId)]?.game?.name
      : undefined,
  );
  return hidden || offline ? undefined : game;
}

export function StatusDot({ status, size = 14 }: { status: string; size?: number }) {
  const styles = useStyles();
  const theme = useTheme();
  const colors: Record<string, string> = {
    online: theme.good,
    idle: theme.warning,
    dnd: theme.danger,
  };
  return (
    <View
      style={[
        styles.status,
        {
          width: size,
          height: size,
          borderRadius: size / 2,
          backgroundColor: colors[status] ?? theme.muted,
        },
      ]}
    />
  );
}

type Props = {
  id: string;
  name: string;
  avatarUrl?: string | null;
  animatedUrl?: string | null;
  /** Left out where it is not known, as for a request. */
  status?: string;
  detail?: string | null;
  serverId?: string;
  /** For lists that show a frame and a nameplate. */
  worn?: CosmeticSlots;
  end?: ReactNode;
  onPress?: () => void;
  testID?: string;
};

/** Someone in a list, with what they play in place of the detail. */
export function PersonRow({
  id,
  name,
  avatarUrl,
  animatedUrl,
  status,
  detail,
  serverId,
  worn,
  end,
  ...rest
}: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const game = useGame(id, serverId);
  const playing =
    game && status && status !== 'offline' && t('gameActivityPlaying', { name: game });
  return (
    <Row
      title={name}
      detail={playing || detail || undefined}
      start={
        <>
          <Nameplate item={worn?.nameplate} />
          <View>
            <FramedAvatar
              name={name}
              url={avatarUrl}
              animatedUrl={animatedUrl}
              size={40}
              frame={worn?.avatar_frame}
            />
            {!!status && (
              <View style={styles.dot}>
                <StatusDot status={status} />
              </View>
            )}
          </View>
        </>
      }
      end={end}
      {...rest}
    />
  );
}

/** A quiet line in place of a list; with `onRetry` it says that something failed. */
export function Note({ text, onRetry }: { text: string; onRetry?: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation();
  return (
    <View style={styles.note}>
      <Text accessibilityRole={onRetry && 'alert'} style={styles.noteText}>
        {text}
      </Text>
      {onRetry && (
        <Button title={t('phone:people.retry')} kind="plain" onPress={onRetry} testID="retry" />
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  status: { borderWidth: 2, borderColor: theme.background },
  dot: { position: 'absolute', right: -2, bottom: -2 },
  note: { padding: space[4], gap: space[3], alignItems: 'center' },
  noteText: { color: theme.muted, textAlign: 'center' },
}));
