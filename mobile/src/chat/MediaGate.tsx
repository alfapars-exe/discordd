/**
 * Decides whether pictures are shown, as the web's UnclassifiedMediaGate does. What the reader
 * calls them wins; only when it is known that they called them nothing does the phone look itself.
 */
import { useCallback, useState, type ReactNode } from 'react';
import { Pressable, Text } from 'react-native';
import { useTranslation } from 'react-i18next';
import { getAuthGeneration } from '../../../client/src/api/client';
import type { UserMediaLabel } from '../../../client/src/api/mediaLabels';
import { useChatContext, type ChatMessage } from '../../../client/src/hooks/useChatContext';
import {
  usePrivateMediaLabel,
  type MediaAnnotationSource,
} from '../../../client/src/hooks/usePrivateMediaLabel';
import type { MediaAnalysis } from '../../../client/src/media/mediaClassifierContract';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useE2EEStore } from '../../../client/src/stores/e2eeStore';
import { useFriendStore } from '../../../client/src/stores/friendStore';
import { usePreferencesStore } from '../../../client/src/stores/preferencesStore';
import {
  annotatedMediaMode,
  automaticMediaMode,
  strictestMediaMode,
  type MediaPolicy,
  type MediaScope,
} from '../../../client/src/utils/mediaVisibility';
import {
  friendshipSnapshotKey,
  relationshipMediaScopes,
} from '../../../client/src/utils/relationshipMediaPolicy';
import { target, themed } from '../ui/theme';
import { useMediaAnalysis, type LocalMediaInput } from './classify';
import { LabelSheet } from './LabelSheet';
import { Notice } from './Notice';

type Privacy = { sensitiveMedia?: MediaPolicy; disturbingMedia?: MediaPolicy };
type Content = (shown: boolean, openLabel?: () => void) => ReactNode;

type Props = {
  message: ChatMessage;
  kind: MediaAnnotationSource['source_kind'];
  /** Exactly what the web calls these pictures; a label on one device is found by it on another. */
  identity: string;
  /** What can be looked at. Without any, only a label or the reader's settings show it. */
  inputs?: LocalMediaInput[];
  /** For a reaction, which others chose: one's own message does not excuse it. */
  reactionScopes?: MediaScope[];
  labelled?: boolean;
  children: Content;
};

const NOTHING: LocalMediaInput[] = [];

export function MediaGate({
  message,
  kind,
  identity,
  inputs = NOTHING,
  reactionScopes,
  labelled = true,
  children,
}: Props) {
  const { channelId } = useChatContext();
  const userId = useAuthStore((s) => s.user?.id);
  const generation = useAuthStore(() => getAuthGeneration());
  const deviceId = useE2EEStore((s) => s.localDeviceId);
  const { ownerId, authGeneration, friendsStatus, friends } = useFriendStore();
  const friendship = { ownerId, authGeneration, friendsStatus, friends };
  const [revealed, setRevealed] = useState<string>();
  const hideAgain = useCallback(() => setRevealed(undefined), []);

  const mine = message.user_id === userId;
  const authorScopes = (): MediaScope[] =>
    kind === 'channel'
      ? ['channels']
      : relationshipMediaScopes(message.user_id, userId, generation, friendship);
  const scopes = reactionScopes ?? authorScopes();
  const source = {
    source_kind: kind,
    channel_id: channelId,
    message_id: message.id,
    revision: message.edited_at ?? 'original',
  };
  const key = JSON.stringify([
    userId,
    generation,
    deviceId,
    source,
    identity,
    scopes,
    kind !== 'channel' && friendshipSnapshotKey(friendship),
  ]);
  const pictures = {
    own: mine && !reactionScopes,
    state: key,
    scopes,
    inputs,
    revealed,
    onReveal: setRevealed,
    quiet: !!reactionScopes,
    children,
  };
  return labelled && userId && !mine ? (
    <Labelled
      key={key}
      source={source}
      identity={identity}
      owner={userId}
      onVisibilityReset={hideAgain}
      pictures={pictures}
    />
  ) : (
    <Pictures key={key} {...pictures} canAnalyze />
  );
}

type PicturesProps = {
  own: boolean;
  /** Everything outside that a tap to reveal holds for. */
  state: string;
  scopes: MediaScope[];
  inputs: LocalMediaInput[];
  revealed?: string;
  onReveal: (state?: string) => void;
  /** Says nothing about what is hidden: there is no room for it at a reaction. */
  quiet: boolean;
  label?: UserMediaLabel;
  canAnalyze: boolean;
  openLabel?: () => void;
  children: Content;
};

function Labelled({
  pictures,
  ...media
}: Parameters<typeof usePrivateMediaLabel>[0] & {
  pictures: Omit<PicturesProps, 'canAnalyze' | 'label'>;
}) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const [open, setOpen] = useState(false);
  const mine = usePrivateMediaLabel(media);
  const openLabel = () => setOpen(true);
  return (
    <>
      <Pictures
        key={mine.label ?? ''}
        {...pictures}
        label={mine.label}
        canAnalyze={mine.canAnalyze}
        openLabel={openLabel}
      />
      {!pictures.quiet && (
        <Pressable
          accessibilityRole="button"
          onPress={openLabel}
          style={styles.label}
          testID="media-label"
        >
          <Text style={styles.note}>{t('mediaAnnotationTitle')}</Text>
        </Pressable>
      )}
      <LabelSheet media={mine} open={open} onClose={() => setOpen(false)} />
    </>
  );
}

function Pictures({
  own,
  state,
  scopes,
  inputs,
  revealed,
  onReveal,
  quiet,
  label,
  canAnalyze,
  openLabel,
  children,
}: PicturesProps) {
  const styles = useStyles();
  const { t } = useTranslation('chat');
  const privacy = usePreferencesStore((s) => s.get<Privacy>('privacy'));
  const modeFor = (analysis?: MediaAnalysis) =>
    own
      ? 'show'
      : strictestMediaMode(
          scopes.map((scope) =>
            label
              ? annotatedMediaMode(privacy, scope, label)
              : automaticMediaMode(privacy, scope, analysis),
          ),
        );
  const { analysis, status, retry } = useMediaAnalysis(
    inputs,
    canAnalyze && !label && modeFor() !== 'show',
  );
  const mode = modeFor(analysis);
  // A tap counts for exactly this state.
  const now = JSON.stringify([
    state,
    privacy,
    mode,
    label,
    status,
    analysis?.sexual,
    analysis?.disturbing,
  ]);
  const shown = mode === 'show' || (mode === 'blur' && revealed === now);
  const blocked = mode === 'block';
  const why = label
    ? blocked
      ? 'mediaSafetyLabeledBlocked'
      : 'mediaSafetyLabeledHidden'
    : blocked
    ? 'mediaSafetyBlocked'
    : 'mediaSafetyUnknown';
  const { frameSampling, videoSampling } = analysis ?? {};
  return (
    <>
      {children(shown, openLabel)}
      {!shown && !quiet && (
        <>
          <Notice
            text={t(why)}
            button={!blocked && t('mediaSafetyReveal')}
            onPress={() => onReveal(now)}
            testID="reveal-media"
          />
          {status === 'loading' && <Text style={styles.note}>{t('mediaAnalysisLoading')}</Text>}
          {frameSampling && (
            <Text style={styles.note}>
              {t('mediaAnalysisFramesSampled', {
                sampled: frameSampling.sampledFrameCount,
                total: frameSampling.totalFrameCount,
              })}
            </Text>
          )}
          {videoSampling && (
            <Text style={styles.note}>
              {t('mediaAnalysisVideoSampled', {
                sampled: videoSampling.sampledFrameCount,
                duration: Math.ceil(videoSampling.durationSeconds),
              })}
            </Text>
          )}
          {status === 'error' && (
            <Notice
              text={t('mediaAnalysisUnknown')}
              button={t('mediaAnalysisRetry')}
              onPress={() => {
                onReveal(undefined);
                retry();
              }}
              testID="analyse-again"
            />
          )}
        </>
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  label: { minHeight: target.touch, justifyContent: 'center', alignSelf: 'flex-start' },
  note: { color: theme.muted, fontSize: 12 },
}));
