import { useEffect } from 'react';
import { Text, View } from 'react-native';
import type { NativeStackScreenProps } from '@react-navigation/native-stack';
import { useTranslation } from 'react-i18next';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useGroupDMStore } from '../../../client/src/stores/groupDMStore';
import { HOME_DESTINATION, useUIStore } from '../../../client/src/stores/uiStore';
import type { PublicUser } from '../../../client/src/types';
import type { GroupDM } from '../../../client/src/types/groupDM';
import { tell, useBusy } from '../people/actions';
import { memberName } from '../people/names';
import type { Routes } from '../routes';
import { Avatar } from '../ui/Avatar';
import { Heading, IconButton, Row } from '../ui/controls';
import { Page } from '../ui/Screen';
import { space, themed, useTheme } from '../ui/theme';
import { GroupMissing } from './GroupDmScreen';
import { useGroup } from './groups';
import { MOST_MEMBERS } from './NewConversationScreen';
import { useGroupActions } from './useGroupActions';

/** The members of a group, its encryption, and what can be done with it. */
export function GroupDetailsScreen({
  route,
  navigation,
}: NativeStackScreenProps<Routes, 'GroupDetails'>) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation(['common', 'phone', 'chat']);
  const { channelId } = route.params;
  const group = useGroup(channelId);
  const actions = useGroupActions(group);
  const { busy, run } = useBusy();
  const confirm = useConfirm();
  const me = useAuthStore((s) => s.user?.id);
  const title = t('phone:dm.details');
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
  if (!group) return <GroupMissing />;

  const mine = group.owner_id === me;
  const { leave, removeMember } = useGroupDMStore.getState();
  const remove = async (member: PublicUser) => {
    const sure = await confirm({
      message: t('phone:dm.removeConfirm', { name: memberName(member) }),
      confirmLabel: t('remove'),
      danger: true,
    });
    if (sure) await tell(removeMember(channelId, member.id));
  };
  const go = async () => {
    const sure = await confirm({
      message: t(leaveText(group, mine), { name: group.name }),
      confirmLabel: t('leaveGroup'),
      danger: true,
    });
    if (!sure) return;
    const left = await leave(channelId);
    await tell(Promise.resolve(left));
    if (left) useUIStore.getState().navigate(HOME_DESTINATION);
  };

  return (
    <Page>
      <View style={styles.top}>
        <Avatar name={group.name} url={group.icon_url} size={80} />
        <Text accessibilityRole="header" style={styles.name}>
          {group.name}
        </Text>
        <Text style={styles.note}>{t('phone:dm.groupEncryption')}</Text>
      </View>
      <Heading>{t('memberCount', { count: group.members.length })}</Heading>
      {group.members.map((member) => (
        <Row
          key={member.id}
          title={memberName(member)}
          detail={member.id === group.owner_id ? t('phone:dm.groupOwner') : `@${member.username}`}
          start={<Avatar name={memberName(member)} url={member.avatar_url} size={40} />}
          end={
            mine &&
            member.id !== me && (
              <IconButton
                icon="close"
                label={`${t('remove')} ${memberName(member)}`}
                color={theme.danger}
                disabled={busy}
                onPress={() => void run(() => remove(member))}
                testID={`remove-${member.id}`}
              />
            )
          }
          onPress={() => navigation.navigate('Profile', { userId: member.id })}
          testID={`member-${member.id}`}
        />
      ))}
      {mine && group.members.length < MOST_MEMBERS && (
        <Row
          title={t('addMember')}
          icon="plus"
          onPress={() => navigation.navigate('GroupAdd', { channelId })}
          testID="add-member"
        />
      )}
      <Row
        title={t('chat:pinnedMessages')}
        icon="pin"
        onPress={() => navigation.navigate('GroupPins', { channelId })}
        testID="open-pins"
      />
      {actions.map((item) => item && <Row key={item.testID} {...item} />)}
      <Row
        title={t('leaveGroup')}
        icon="close"
        danger
        disabled={busy}
        onPress={() => void run(go)}
        testID="group-leave"
      />
    </Page>
  );
}

/** The server gives the group of a leaving owner to whoever has been in it longest. */
function leaveText(group: GroupDM, mine: boolean) {
  if (group.members.length === 1) return 'phone:dm.leaveLast';
  return mine ? 'phone:dm.leaveOwner' : 'phone:dm.leaveConfirm';
}

const useStyles = themed((theme) => ({
  top: { alignItems: 'center', gap: space[2], padding: space[5] },
  name: { color: theme.title, fontSize: 22, fontWeight: '800', textAlign: 'center' },
  note: { color: theme.muted, fontSize: 14, textAlign: 'center' },
}));
