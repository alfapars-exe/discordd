import { useState } from 'react';
import { StackActions, useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import * as api from '../../../../client/src/api/profile';
import { changeLanguage, SUPPORTED_LANGUAGES, type Language } from '../../../../client/src/i18n';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type { APIResponse, User } from '../../../../client/src/types';
import { showApiError } from '../../../../client/src/utils/apiError';
import { sniffImageKind } from '../../../../client/src/utils/imageSniff';
import { pickPictures } from '../../client/pick';
import { Button, Field, Heading, Row, SwitchRow } from '../../ui/controls';
import { SelectRow } from '../../ui/inputs';
import { ProfileCard } from '../cosmetics/ProfileCard';
import { useDraft, useOwner, useTask } from '../hooks';
import { ExactField, Form, Note } from '../parts';
import { setPrivacy, usePrivacy } from '../privacy';
import { AvatarCrop } from './AvatarCrop';
import { ColorField, isColor } from './ColorField';

const BIO = 190;
const MAX_SIZE = 8 * 1024 * 1024;

type Key =
  | 'username'
  | 'display_name'
  | 'custom_status'
  | 'pronouns'
  | 'bio'
  | 'accent_color'
  | 'language';
type Texts = Record<Key, string>;

/** The way the server keeps a text, so that "changed" means the same here. */
const asKept = (key: Key, value: string) =>
  key === 'bio' ? value.replace(/\r/g, '').trim() : key === 'pronouns' ? value.trim() : value;

export function Profile() {
  const user = useAuthStore((s) => s.user);
  return user && <Editor key={user.id} user={user} />;
}

function Editor({ user }: { user: User }) {
  const { t, i18n } = useTranslation('settings');
  const navigation = useNavigation();
  const toast = useToastStore((s) => s.addToast);
  const owner = useOwner();
  const [busy, run] = useTask();
  const [edits, setEdits] = useState<Partial<Texts>>({});
  const [avatar, setAvatar] = useState<File>();
  const [cropping, setCropping] = useState<File>();
  // Null takes the saved banner away.
  const [banner, setBanner] = useState<File | null>();

  const saved = (key: Key) => user[key] ?? '';
  const now = (key: Key) => edits[key] ?? saved(key);
  const changed = (Object.keys(edits) as Key[]).filter(
    (key) => asKept(key, now(key)) !== saved(key),
  );
  const edited = changed.length > 0 || !!avatar || banner !== undefined;
  const bioLength = [...asKept('bio', now('bio'))].length;
  const color = now('accent_color');
  useDraft(edited || busy);

  const field = (key: Key) => ({
    value: now(key),
    onChangeText: (value: string) => setEdits((before) => ({ ...before, [key]: value })),
    editable: !busy,
    testID: `profile-${key}`,
  });

  /** A picture from the phone that the server will take. */
  const choose = async (failure: string) => {
    try {
      const [file] = await pickPictures();
      if (!file) return undefined;
      if (file.size > MAX_SIZE) {
        toast('error', t('avatarMaxSize'));
        return undefined;
      }
      const kind = await sniffImageKind(file);
      if (kind === 'webp-animated') {
        toast('error', t('avatarAnimatedWebpUnsupported'));
        return undefined;
      }
      return { file, kind };
    } catch {
      toast('error', t(failure));
      return undefined;
    }
  };

  const chooseAvatar = async () => {
    const chosen = await choose('avatarUploadError');
    // Cutting would leave one still picture of a GIF; the server cuts those.
    if (chosen?.kind === 'gif') setAvatar(chosen.file);
    else setCropping(chosen?.file);
  };
  const chooseBanner = async () => {
    const chosen = await choose('profileBannerUploadError');
    if (chosen) setBanner(chosen.file);
  };

  const save = () =>
    run(async () => {
      const context = { expectedUserId: owner.id, isCurrent: owner.current };
      const { updateUser } = useAuthStore.getState();
      /** What the server answered, unless it refused or the person is gone. */
      const answer = <T,>(result: APIResponse<T>, failure: string) => {
        if (!owner.current()) return undefined;
        if (result.success && result.data) return result.data;
        showApiError(result, { fallbackKey: `settings:${failure}` });
        return undefined;
      };

      if (avatar) {
        const data = answer(await api.uploadAvatar(avatar, context), 'avatarUploadError');
        if (!data) return;
        updateUser({
          // The address stays the same, so the old picture would stay on screen.
          avatar_url: `${data.avatar_url ?? ''}?t=${Date.now()}`,
          avatar_animated_url: data.avatar_animated_url ?? null,
        });
        setAvatar(undefined);
      }
      if (banner !== undefined) {
        const data = answer(
          await (banner ? api.uploadBanner(banner, context) : api.deleteBanner(context)),
          'profileBannerUploadError',
        );
        if (!data) return;
        updateUser({
          banner_url: data.banner_url ?? null,
          banner_animated_url: data.banner_animated_url ?? null,
        });
        setBanner(undefined);
      }
      if (changed.length) {
        const sent = Object.fromEntries(changed.map((key) => [key, asKept(key, now(key))]));
        const data = answer(await api.updateProfile(sent, context), 'profileSaveError');
        if (!data) return;
        const { language, ...texts } = sent;
        if (language) await changeLanguage(language);
        const kept = data as unknown as Partial<Texts>;
        updateUser({
          ...Object.fromEntries(Object.keys(texts).map((key) => [key, kept[key as Key] ?? null])),
          ...(language && { language: language as Language }),
        });
      }
      // What was typed meanwhile is still to be saved.
      setEdits((typed) => (typed === edits ? {} : typed));
      // In the language that may just have been chosen.
      toast('success', i18n.t('settings:profileSaved'));
    });

  const avatarUrl = avatar && URL.createObjectURL(avatar);
  const bannerUrl = banner && URL.createObjectURL(banner);
  return (
    <>
      <Form>
        <Note>{t('profilePreview')}</Note>
        <ProfileCard
          username={now('username') || user.username}
          displayName={now('display_name')}
          customStatus={now('custom_status')}
          pronouns={now('pronouns')}
          bio={now('bio')}
          accentColor={isColor(color) ? color : user.accent_color}
          avatarUrl={avatarUrl ?? user.avatar_url}
          animatedAvatarUrl={avatarUrl ? null : user.avatar_animated_url}
          bannerUrl={banner === undefined ? user.banner_url : bannerUrl}
          animatedBannerUrl={banner === undefined ? user.banner_animated_url : null}
        />
        <Button
          title={t('phone:account.changeAvatar')}
          kind="plain"
          disabled={busy}
          onPress={() => void chooseAvatar()}
          testID="change-avatar"
        />
        <Note>{t('phone:account.avatarRule')}</Note>
        <Button
          title={t('profileBannerUpload')}
          kind="plain"
          disabled={busy}
          onPress={() => void chooseBanner()}
          testID="change-banner"
        />
        {!!(banner === undefined ? user.banner_url : banner) && (
          <Button
            title={t('profileBannerRemove')}
            kind="plain"
            disabled={busy}
            onPress={() => setBanner(user.banner_url ? null : undefined)}
            testID="remove-banner"
          />
        )}
        <Note>{t('profileBannerHint')}</Note>
        <ExactField
          {...field('username')}
          label={t('username')}
          placeholder={t('usernamePlaceholder')}
          maxLength={32}
          onChangeText={(text) => field('username').onChangeText(text.replace(/\W/g, ''))}
        />
        <Note>{t('usernameHint')}</Note>
        <Field
          {...field('display_name')}
          label={t('displayName')}
          placeholder={t('displayNamePlaceholder')}
          maxLength={32}
        />
        <Field
          {...field('custom_status')}
          label={t('customStatus')}
          placeholder={t('customStatusPlaceholder')}
          maxLength={128}
        />
        <Field
          {...field('pronouns')}
          label={t('profilePronouns')}
          placeholder={t('profilePronounsPlaceholder')}
          maxLength={40}
        />
        <Field
          {...field('bio')}
          label={t('profileBio')}
          placeholder={t('profileBioPlaceholder')}
          multiline
        />
        <Note tone={bioLength > BIO ? 'error' : 'plain'} testID="bio-length">
          {`${bioLength}/${BIO}`}
        </Note>
        <ColorField
          label={t('profileAccentColor')}
          value={color}
          onChange={field('accent_color').onChangeText}
          testID="accent"
        />
        {!!color && (
          <Button
            title={t('profileAccentColorReset')}
            kind="plain"
            onPress={() => field('accent_color').onChangeText('')}
            testID="accent-reset"
          />
        )}
      </Form>
      <SelectRow
        title={t('language')}
        value={now('language') || i18n.language}
        choices={Object.entries(SUPPORTED_LANGUAGES).map(([value, title]) => ({ value, title }))}
        onChange={field('language').onChangeText}
        disabled={busy}
        testID="profile-language"
      />
      <Form>
        {edited && <Note>{t('unsavedChanges')}</Note>}
        <Button
          title={t('saveChanges')}
          busy={busy}
          disabled={!edited || !isColor(color) || bioLength > BIO}
          onPress={() => void save()}
          testID="profile-save"
        />
      </Form>

      <Heading>{t('profileShowcase')}</Heading>
      <Row
        title={t('profileShowcase')}
        detail={t('profileAllFree')}
        icon="edit"
        onPress={() =>
          navigation.dispatch(StackActions.push('Settings', { section: 'profile-showcase' }))
        }
        testID="open-showcase"
      />
      <Audience />
      {cropping && (
        <AvatarCrop
          file={cropping}
          onClose={() => setCropping(undefined)}
          onDone={(file) => {
            setAvatar(file);
            setCropping(undefined);
          }}
        />
      )}
    </>
  );
}

/** Who sees the profile and hears of its changes. */
function Audience() {
  const { t } = useTranslation('settings');
  const { profileAudience = 'all_servers', shareProfileUpdates = true } = usePrivacy();
  const audiences = [
    { value: 'all_servers', title: t('privacyControls.profileAudienceAll') },
    { value: 'small_servers', title: t('privacyControls.profileAudienceSmall') },
    { value: 'friends_only', title: t('privacyControls.profileAudienceFriends') },
  ] as const;
  return (
    <>
      <Heading>{t('privacyControls.profileAudience')}</Heading>
      <Form>
        <Note>{t('privacyControls.profileAudienceHint')}</Note>
      </Form>
      <SelectRow
        title={t('privacyControls.profileAudience')}
        value={profileAudience}
        choices={audiences}
        onChange={(value) => setPrivacy(() => ({ profileAudience: value }))}
        testID="profile-audience"
      />
      <SwitchRow
        title={t('privacyControls.profileUpdates')}
        detail={t('privacyControls.profileUpdatesHint')}
        value={shareProfileUpdates}
        onChange={(value) => setPrivacy(() => ({ shareProfileUpdates: value }))}
        testID="share-profile-updates"
      />
    </>
  );
}
