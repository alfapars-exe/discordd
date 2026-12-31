import { useState } from 'react';
import { ScrollView } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { updateProfile } from '../../../client/src/api/profile';
import { useAuthStore } from '../../../client/src/stores/authStore';
import type { UserStatus } from '../../../client/src/types';
import { showApiError } from '../../../client/src/utils/apiError';
import { useSocket } from '../Session';
import { Avatar } from '../ui/Avatar';
import { Button, Field, Row } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { TabScreen } from '../ui/Screen';
import { Sheet } from '../ui/Sheet';
import { useOwner, useTask } from './hooks';
import { Form } from './parts';

export function YouScreen() {
  const { t } = useTranslation(['common', 'settings']);
  const navigation = useNavigation();
  const { sendPresenceUpdate } = useSocket();
  const user = useAuthStore((s) => s.user);
  const logout = useAuthStore((s) => s.logout);
  const status = useAuthStore((s) => s.manualStatus);
  const setStatus = useAuthStore((s) => s.setManualStatus);
  const [writing, setWriting] = useState(false);
  if (!user) return null;

  const statuses: { value: UserStatus; title: string }[] = [
    { value: 'online', title: t('online') },
    { value: 'idle', title: t('idle') },
    { value: 'dnd', title: t('dnd') },
    { value: 'offline', title: t('invisible') },
  ];
  const name = user.display_name || user.username;
  return (
    <TabScreen title={name}>
      <ScrollView>
        <Row
          title={name}
          detail={[`@${user.username}`, user.pronouns].filter(Boolean).join(' · ')}
          start={<Avatar name={name} url={user.avatar_url} size={64} />}
          onPress={() => navigation.navigate('Profile', { userId: user.id })}
          testID="own-profile"
        />
        <Row
          title={t('settings:profile')}
          icon="edit"
          onPress={() => navigation.navigate('Settings', { section: 'profile' })}
          testID="edit-profile"
        />
        <SelectRow
          title={t('setStatus')}
          value={status}
          choices={statuses}
          onChange={(next) => {
            setStatus(next);
            sendPresenceUpdate(next);
          }}
          testID="presence"
        />
        <Row
          title={t('settings:customStatus')}
          detail={user.custom_status || t('settings:customStatusPlaceholder')}
          onPress={() => setWriting(true)}
          testID="custom-status"
        />
        <Row
          title={t('settings:title')}
          icon="settings"
          onPress={() => navigation.navigate('Settings')}
          testID="settings"
        />
        {user.is_platform_admin === true && (
          <Row
            title={t('settings:platformSettings')}
            icon="shield"
            onPress={() => navigation.navigate('Admin')}
            testID="open-admin"
          />
        )}
        <Row title={t('settings:logOut')} danger onPress={() => void logout()} testID="logout" />
      </ScrollView>
      <Sheet open={writing} onClose={() => setWriting(false)} title={t('settings:customStatus')}>
        <CustomStatus onDone={() => setWriting(false)} />
      </Sheet>
    </TabScreen>
  );
}

function CustomStatus({ onDone }: { onDone: () => void }) {
  const { t } = useTranslation(['settings', 'common']);
  const { id, current } = useOwner();
  const saved = useAuthStore((s) => s.user?.custom_status ?? '');
  const updateUser = useAuthStore((s) => s.updateUser);
  const [text, setText] = useState(saved);
  const [busy, run] = useTask();

  const save = (value: string) =>
    run(async () => {
      const result = await updateProfile(
        { custom_status: value.trim() },
        { expectedUserId: id, isCurrent: current },
      );
      if (!current()) return;
      if (!result.success || !result.data) {
        showApiError(result, { fallbackKey: 'settings:profileSaveError' });
        return;
      }
      updateUser({ custom_status: result.data.custom_status });
      onDone();
    });

  return (
    <Form>
      <Field
        label={t('customStatus')}
        value={text}
        onChangeText={setText}
        placeholder={t('customStatusPlaceholder')}
        maxLength={128}
        testID="custom-status-text"
      />
      <Button
        title={t('saveChanges')}
        busy={busy}
        disabled={text.trim() === saved}
        onPress={() => void save(text)}
        testID="custom-status-save"
      />
      {!!saved && (
        <Button
          title={t('common:clear')}
          kind="plain"
          disabled={busy}
          onPress={() => void save('')}
          testID="custom-status-clear"
        />
      )}
    </Form>
  );
}
