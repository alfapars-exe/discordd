import { useEffect, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import {
  ACCESSIBILITY_NUMBER_RANGES as ranges,
  NOTIFICATION_DURATION_OPTIONS,
} from '../../../client/src/utils/accessibilityPreferenceDefaults';
import { previewTextToSpeech, supportsTextToSpeech } from '../../../client/src/utils/textToSpeech';
import { Button, Heading, SwitchRow } from '../ui/controls';
import { SelectRow, Slider } from '../ui/inputs';
import { Form, Note, Related, SyncStatus } from './parts';
import { Preview } from './Preview';
import { stopSpeaking } from './speech';

const px = (value: number) => `${value} px`;
const percent = (value: number) => `${value}%`;

export function Accessibility() {
  const { t } = useTranslation('settings');
  const s = useAccessibilityStore();
  const toggle = (name: string, value: boolean, onChange: (value: boolean) => void) => (
    <SwitchRow
      title={t(`acc.${name}`)}
      detail={t(`acc.${name}Desc`)}
      value={value}
      onChange={onChange}
      testID={`acc-${name}`}
    />
  );
  return (
    <>
      <SyncStatus />
      <Preview />

      <Heading>{t('acc.textReadability')}</Heading>
      <Slider
        title={t('acc.chatFontSize')}
        value={s.chatFontSize}
        min={ranges.chatFontSize[0]}
        max={ranges.chatFontSize[1]}
        show={px}
        onChange={s.setChatFontSize}
        onDone={s.setChatFontSize}
        testID="acc-chatFontSize"
      />
      <Note>{t('acc.chatFontSizeDesc')}</Note>
      {toggle('alwaysUnderlineLinks', s.alwaysUnderlineLinks, s.setAlwaysUnderlineLinks)}
      {toggle('showDisplayNameStyles', s.showDisplayNameStyles, s.setShowDisplayNameStyles)}

      <Heading>{t('acc.visualDensity')}</Heading>
      <SelectRow
        title={t('acc.uiDensity')}
        value={s.density}
        choices={[
          { value: 'compact', title: t('acc.densityCompact') },
          { value: 'default', title: t('acc.densityDefault') },
          { value: 'cozy', title: t('acc.densityCozy') },
        ]}
        onChange={s.setDensity}
        testID="acc-density"
      />
      <Note>{t('acc.uiDensityDesc')}</Note>
      <SelectRow
        title={t('acc.messageStyle')}
        value={s.messageStyle}
        choices={[
          { value: 'default', title: t('acc.densityDefault') },
          { value: 'compact', title: t('acc.densityCompact') },
        ]}
        onChange={s.setMessageStyle}
        testID="acc-messageStyle"
      />
      <Note>{t('acc.messageStyleDesc')}</Note>
      <Slider
        title={t('acc.messageGroupGap')}
        value={s.messageGroupGapPx}
        min={ranges.messageGroupGapPx[0]}
        max={ranges.messageGroupGapPx[1]}
        show={px}
        onChange={s.setMessageGroupGapPx}
        onDone={s.setMessageGroupGapPx}
        testID="acc-messageGroupGap"
      />
      <Note>{t('acc.messageGroupGapDesc')}</Note>

      <Heading>{t('acc.colorContrast')}</Heading>
      <Slider
        title={t('acc.saturation')}
        value={s.saturation}
        min={ranges.saturation[0]}
        max={ranges.saturation[1]}
        step={5}
        show={percent}
        onChange={s.setSaturation}
        onDone={s.setSaturation}
        testID="acc-saturation"
      />
      <Note>{t('acc.saturationDesc')}</Note>
      {toggle('saturateCustom', s.saturateCustomColors, s.setSaturateCustomColors)}
      {toggle('highContrast', s.highContrast, s.setHighContrast)}
      {toggle('syncHighContrast', s.syncHighContrast, s.setSyncHighContrast)}
      {toggle('showSwitchIndicators', s.showSwitchIndicators, s.setShowSwitchIndicators)}
      <SelectRow
        title={t('acc.roleColors')}
        value={s.roleColorMode}
        choices={(['names', 'dots', 'hidden'] as const).map((value) => ({
          value,
          title: t(`acc.roleColors.${value}`),
        }))}
        onChange={s.setRoleColorMode}
        testID="acc-roleColors"
      />
      <Note>{t('acc.roleColorsDesc')}</Note>
      <SelectRow
        title={t('acc.officialMessages')}
        value={s.officialMessageStyle}
        choices={(['default', 'subtle', 'prominent'] as const).map((value) => ({
          value,
          title: t(`acc.officialMessages.${value}`),
        }))}
        onChange={s.setOfficialMessageStyle}
        testID="acc-officialMessages"
      />
      <Note>{t('acc.officialMessagesDesc')}</Note>

      <Heading>{t('acc.reducedMotion')}</Heading>
      {toggle('reduceMotion', s.reduceMotion, s.setReduceMotion)}
      {toggle('syncReducedMotion', s.syncReducedMotion, s.setSyncReducedMotion)}
      {toggle('disableAnimatedEmoji', s.disableAnimatedEmoji, s.setDisableAnimatedEmoji)}
      {toggle('autoplayGifs', s.autoplayGifs, s.setAutoplayGifs)}
      <SelectRow
        title={t('acc.stickerAnimation')}
        value={s.stickerAnimation}
        choices={(['always', 'interaction', 'never'] as const).map((value) => ({
          value,
          title: t(`acc.stickerAnimation.${value}`),
        }))}
        onChange={s.setStickerAnimation}
        testID="acc-stickerAnimation"
      />
      <Note>{t('acc.stickerAnimationDesc')}</Note>
      <NotificationDuration />

      <Heading>{t('acc.audioScreenReader')}</Heading>
      <SoundVolume />
      <TextToSpeech />
      {toggle('showImageDescriptions', s.showImageDescriptions, s.setShowImageDescriptions)}
      {toggle('legacyComposer', s.legacyComposer, s.setLegacyComposer)}
      <Related section="appearance" />
    </>
  );
}

export function NotificationDuration() {
  const { t } = useTranslation('settings');
  const seconds = useAccessibilityStore((s) => s.notificationDuration);
  const setSeconds = useAccessibilityStore((s) => s.setNotificationDuration);
  return (
    <>
      <SelectRow
        title={t('acc.notificationDuration')}
        value={seconds}
        choices={NOTIFICATION_DURATION_OPTIONS.map((value) => ({
          value,
          title: t('notifications.delaySeconds', { count: value }),
        }))}
        onChange={setSeconds}
        testID="acc-notificationDuration"
      />
      <Note>{t('acc.notificationDurationDesc')}</Note>
    </>
  );
}

export function SoundVolume() {
  const { t } = useTranslation('settings');
  const volume = useAccessibilityStore((s) => s.notificationSoundVolume);
  const setVolume = useAccessibilityStore((s) => s.setNotificationSoundVolume);
  return (
    <>
      <Slider
        title={t('acc.notificationVolume')}
        value={volume}
        min={ranges.notificationSoundVolume[0]}
        max={ranges.notificationSoundVolume[1]}
        step={5}
        show={percent}
        onDone={setVolume}
        testID="acc-notificationVolume"
      />
      <Note>{t('acc.notificationVolumeDesc')}</Note>
    </>
  );
}

export function TextToSpeech() {
  const { t } = useTranslation('settings');
  const s = useAccessibilityStore();
  const speaks = supportsTextToSpeech();
  const sampled = useRef(false);
  useEffect(
    () => () => {
      if (sampled.current) stopSpeaking();
    },
    [],
  );
  return (
    <>
      <SwitchRow
        title={t('acc.ttsEnabled')}
        detail={t(speaks ? 'acc.ttsEnabledDesc' : 'phone:preferences.speechLater')}
        value={s.ttsEnabled}
        onChange={s.setTtsEnabled}
        testID="acc-ttsEnabled"
      />
      <Slider
        title={t('acc.ttsRate')}
        value={s.ttsRate}
        min={ranges.ttsRate[0]}
        max={ranges.ttsRate[1]}
        step={0.1}
        show={(rate) => `${rate.toFixed(1)}×`}
        onDone={s.setTtsRate}
        testID="acc-ttsRate"
      />
      <Form>
        <Button
          title={t('acc.ttsPreview')}
          kind="plain"
          disabled={!speaks}
          onPress={() => {
            sampled.current = previewTextToSpeech(t('acc.ttsPreviewText'));
          }}
          testID="acc-ttsPreview"
        />
      </Form>
    </>
  );
}
