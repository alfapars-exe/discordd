import { useEffect } from 'react';
import { Text, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import type { DMChannelWithUser } from '../../../client/src/types';
import { useBusy } from '../people/actions';
import { StatusDot } from '../people/Person';
import type { Routes } from '../routes';
import { Avatar } from '../ui/Avatar';
import { Row, SwitchRow } from '../ui/controls';
import { ListState } from '../ui/ListState';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { dmName, isNotes, toastError, useDm, useStatus } from './dms';
import { useDmActions } from './useDmActions';

/** Who a conversation is with, its encryption, and what can be done with it. */
export function DmDetailsScreen({
  route,
  navigation,
}: NativeStackScreenProps<Routes, 'DmDetails'>) {
  const { t } = useTranslation(['phone', 'chat', 'e2ee', 'common']);
  const me = useAuthStore((s) => s.user?.id);
  const dm = useDm(route.params.channelId);
  const { items, sheets } = useDmActions(dm);
  const title = t('dm.details');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);

  if (!dm) return <ListState loading={false} empty={t('common:dmOpenFailed')} />;
  const notes = isNotes(dm, me);
  return (
    <Page>
      <Person dm={dm} />
      <Encryption dm={dm} />
      {!notes && (
        <Row
          title={t('e2ee:trustPanelTitle')}
          icon="shield"
          onPress={() => navigation.navigate('SafetyNumber', { userId: dm.other_user.id })}
          testID="open-safety"
        />
      )}
      <Row
        title={t('chat:pinnedMessages')}
        icon="pin"
        onPress={() => navigation.navigate('DmPins', { channelId: dm.id })}
        testID="open-pins"
      />
      {!notes && items.map((item) => item && <Row key={item.testID} {...item} />)}
      {sheets}
    </Page>
  );
}

function Person({ dm }: { dm: DMChannelWithUser }) {
  const styles = useStyles();
  const status = useStatus(dm);
  const name = dmName(dm);
  return (
    <View style={styles.person}>
      <Avatar name={name} url={dm.other_user.avatar_url} size={80} />
      <Text accessibilityRole="header" style={styles.name}>
        {name}
      </Text>
      <View style={styles.line}>
        {!!status && <StatusDot status={status} />}
        <Text style={styles.username}>@{dm.other_user.username}</Text>
      </View>
    </View>
  );
}

function Encryption({ dm }: { dm: DMChannelWithUser }) {
  const { t } = useTranslation(['e2ee', 'phone']);
  const confirm = useConfirm();
  const { busy, run } = useBusy();
  const change = async (on: boolean) => {
    const action = t(on ? 'enableE2EE' : 'disableE2EE');
    const sure = await confirm({
      title: action,
      message: t(on ? 'enableE2EEConfirmDM' : 'disableE2EEConfirmDM'),
      confirmLabel: action,
      danger: !on,
    });
    if (!sure) return;
    if (await useDMStore.getState().toggleE2EE(dm.id, on))
      useToastStore.getState().addToast('success', t(on ? 'e2eeEnabled' : 'e2eeDisabled'));
    else toastError(t('e2eeToggleFailed'));
  };
  return (
    <SwitchRow
      title={t('phone:dm.encryption')}
      value={dm.e2ee_enabled}
      disabled={busy}
      onChange={(on) => void run(() => change(on))}
      testID="encryption"
    />
  );
}

const useStyles = themed((theme) => ({
  person: { alignItems: 'center', gap: space[2], padding: space[5] },
  name: { color: theme.title, fontSize: 22, fontWeight: '800' },
  line: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
  username: { color: theme.muted, fontSize: 14 },
}));
