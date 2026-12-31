import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { usePreferencesStore } from '../../../../client/src/stores/preferencesStore';
import { getNotificationPreferences } from '../../../../client/src/utils/notificationPreferences';
import {
  playVoiceEventSound,
  previewIncomingCallSound,
  VOICE_SOUND_EVENTS,
  VOICE_SOUND_PREFERENCES,
} from '../../../../client/src/utils/sounds';
import { Row } from '../../ui/controls';
import { Sheet } from '../../ui/Sheet';

/** Lets the sounds of a call be heard; one that was turned off stays silent. */
export function SoundPreviews() {
  const { t } = useTranslation(['settings', 'phone']);
  const [open, setOpen] = useState(false);
  usePreferencesStore((s) => s.data);
  const chosen = getNotificationPreferences();
  const title = t('phone:voice.hearSounds');
  return (
    <>
      <Row title={title} icon="speaker" onPress={() => setOpen(true)} testID="voice-hear" />
      <Sheet open={open} onClose={() => setOpen(false)} title={title}>
        <Row
          title={t('notifications.incomingCallSound')}
          disabled={chosen.muteAllSounds || !chosen.incomingCallSound}
          onPress={previewIncomingCallSound}
          testID="hear-incoming"
        />
        {VOICE_SOUND_EVENTS.map((event) => (
          <Row
            key={event}
            title={t(`notifications.voiceEffects.${event}`)}
            disabled={chosen.muteAllSounds || !chosen[VOICE_SOUND_PREFERENCES[event]]}
            onPress={() => playVoiceEventSound(event)}
            testID={`hear-${event}`}
          />
        ))}
      </Sheet>
    </>
  );
}
