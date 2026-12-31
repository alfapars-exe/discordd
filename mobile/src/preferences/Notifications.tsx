import { useTranslation } from 'react-i18next';
import {
  DEFAULT_NOTIFICATION_PREFERENCES,
  type NotificationPreferences,
} from '../../../client/src/utils/notificationPreferenceDefaults';
import { previewNotificationSound } from '../../../client/src/utils/sounds';
import { Heading, Row, SwitchRow } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { NotificationDuration, SoundVolume, TextToSpeech } from './Accessibility';
import { useChoices } from './choices';
import { Note, SyncStatus } from './parts';

type Field = keyof NotificationPreferences;

const events: [Field, string][] = [
  ['channelMessageNotifications', 'channelMessages'],
  ['streamNotifications', 'stream'],
  ['onlineFriendNotifications', 'onlineFriends'],
  ['friendAnniversaryNotifications', 'anniversary'],
  ['profileUpdateNotifications', 'profileUpdates'],
  ['upcomingEventNotifications', 'upcomingEvents'],
];
const sounds: Field[] = ['messageSound', 'currentChannelSound', 'incomingCallSound'];
const voiceSounds: [Field, string][] = [
  ['voiceStreamStartSound', 'streamStart'],
  ['voiceStreamStopSound', 'streamStop'],
  ['voiceJoinSound', 'join'],
  ['voiceLeaveSound', 'leave'],
  ['voiceWatchStartSound', 'watchStart'],
  ['voiceWatchStopSound', 'watchStop'],
  ['voiceMuteSound', 'mute'],
  ['voiceUnmuteSound', 'unmute'],
  ['voiceDeafenSound', 'deafen'],
  ['voiceUndeafenSound', 'undeafen'],
];

export function Notifications() {
  const { t } = useTranslation('settings');
  const [stored, change] = useChoices<NotificationPreferences>('notifications');
  const chosen = { ...DEFAULT_NOTIFICATION_PREFERENCES, ...stored };
  const toggle = (field: Field, title: string, detail?: string, disabled?: boolean) => (
    <SwitchRow
      key={field}
      title={t(`notifications.${title}`)}
      detail={detail && t(`notifications.${detail}`)}
      disabled={disabled}
      value={chosen[field] === true}
      onChange={(value) => change({ [field]: value })}
      testID={`notify-${field}`}
    />
  );
  return (
    <>
      <SyncStatus />
      {events.map(([field, name]) => toggle(field, name, `${name}Desc`))}
      <SelectRow
        title={t('notifications.reactions')}
        value={chosen.reactionMode}
        choices={[
          { value: 'all', title: t('notifications.reactionAll') },
          { value: 'direct', title: t('notifications.reactionDirect') },
          { value: 'none', title: t('notifications.reactionNone') },
        ]}
        onChange={(reactionMode) => change({ reactionMode })}
        testID="notify-reactionMode"
      />

      <Heading>{t('notifications.sounds')}</Heading>
      {toggle('muteAllSounds', 'muteAll', 'muteAllDesc')}
      {sounds.map((name) => toggle(name, name, `${name}Desc`, chosen.muteAllSounds))}
      <SelectRow
        title={t('notifications.soundPack')}
        value={chosen.soundPack}
        choices={[
          { value: 'classic', title: t('notifications.soundClassic') },
          { value: 'soft', title: t('notifications.soundSoft') },
          { value: 'minimal', title: t('notifications.soundMinimal') },
        ]}
        disabled={chosen.muteAllSounds}
        onChange={(soundPack) => change({ soundPack })}
        testID="notify-soundPack"
      />
      <Row
        title={t('acc.preview')}
        detail={t('notifications.soundPack')}
        icon="speaker"
        disabled={chosen.muteAllSounds}
        onPress={previewNotificationSound}
        testID="notify-soundPack-preview"
      />
      <Note>{t('notifications.voiceEffectsDesc')}</Note>
      {voiceSounds.map(([field, name]) =>
        toggle(field, `voiceEffects.${name}`, undefined, chosen.muteAllSounds),
      )}

      <Heading>{t('notifications.advanced')}</Heading>
      <NotificationDuration />
      <SoundVolume />
      <TextToSpeech />

      <Emails />
    </>
  );
}

const categories = ['communication', 'social', 'announcements', 'tips', 'recommendations'] as const;
type EmailChoices = Record<(typeof categories)[number] | 'marketingUnsubscribed', boolean>;

function Emails() {
  const { t } = useTranslation('settings');
  const [chosen, change] = useChoices<EmailChoices>('email_preferences');
  const none = chosen.marketingUnsubscribed === true;
  return (
    <>
      <Heading>{t('notifications.email')}</Heading>
      <Note>{t('notifications.emailDesc')}</Note>
      {categories.map((name) => (
        <SwitchRow
          key={name}
          title={t(`notifications.emailCategories.${name}`)}
          detail={t(`notifications.emailCategories.${name}Desc`)}
          disabled={none}
          value={!none && chosen[name] !== false}
          onChange={(value) => change({ [name]: value })}
          testID={`email-${name}`}
        />
      ))}
      <SwitchRow
        title={t('notifications.unsubscribe')}
        detail={t('notifications.unsubscribeDesc')}
        value={none}
        onChange={(marketingUnsubscribed) => change({ marketingUnsubscribed })}
        testID="email-unsubscribe"
      />
      <Note>{t('notifications.securityEmailNote')}</Note>
    </>
  );
}
