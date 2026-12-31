import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { ActivityIndicator, Text, View } from 'react-native';
import { StackActions, useFocusEffect, useNavigation, useRoute } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { useAuthStore } from '../../../client/src/stores/authStore';
import { useMemberStore } from '../../../client/src/stores/memberStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { copyToClipboard } from '../../../client/src/utils/constants';
import { hasPermission, Permissions, type Permission } from '../../../client/src/utils/permissions';
import { Button } from '../ui/controls';
import { space, themed } from '../ui/theme';

/** Any of these opens the settings of a server, as on the web. */
export const managers: Permission[] = [
  Permissions.Admin,
  Permissions.ManageChannels,
  Permissions.ManageRoles,
  Permissions.KickMembers,
  Permissions.BanMembers,
  Permissions.ManageExpressions,
];
/** The same with the sections that have a permission of their own. */
export const serverAdmin: Permission[] = [
  ...managers,
  Permissions.ManageSoundboard,
  Permissions.MuteMembers,
  Permissions.ManageApplications,
];

/** This person as a member of the server; undefined while the members are not known. */
export function useMe(serverId: string) {
  const id = useAuthStore((s) => s.user?.id);
  return useMemberStore((s) => s.membersByServer[serverId]?.find((member) => member.id === id));
}

/** Whether this person has one of the permissions; undefined while that is not known. */
export function usePermission(serverId: string, ...wanted: Permission[]): boolean | undefined {
  const known = useMemberStore((s) => !!s.membersByServer[serverId]);
  const held = useMe(serverId)?.effective_permissions ?? 0;
  return known ? wanted.some((one) => hasPermission(held, one)) : undefined;
}

/** For a settings section's `useAllowed`: the server is the one the page is about. */
export const allowedWith =
  (...wanted: Permission[]) =>
  () =>
    !!usePermission((useRoute().params as { serverId: string }).serverId, ...wanted);

/** Tells how a request went. */
export function tell(ok: boolean, good: string, bad: string) {
  useToastStore.getState().addToast(ok ? 'success' : 'error', ok ? good : bad);
}

/** Copies and tells whether it worked. */
export const copy = (text: string, good: string, bad: string) =>
  copyToClipboard(text).then(
    () => tell(true, good, ''),
    () => tell(false, '', bad),
  );

/** What stands in the place of a list: loading, empty, refused or failed. */
export function Notice({
  text,
  busy,
  onRetry,
}: {
  text?: string;
  busy?: boolean;
  onRetry?: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('servers');
  return (
    <View style={styles.notice}>
      {busy && <ActivityIndicator accessibilityLabel={t('loading')} testID="loading" />}
      {!!text && <Text style={styles.noticeText}>{text}</Text>}
      {onRetry && <Button title={t('retryInvite')} kind="plain" onPress={onRetry} testID="retry" />}
    </View>
  );
}

/**
 * A page about one server. Several shared stores hold only the chosen server's
 * data, so the page chooses its server, and waits until who may do what is known.
 */
export function ServerPage({
  serverId,
  needs,
  children,
}: {
  serverId: string;
  /** One of these permissions. */
  needs?: Permission[];
  children: ReactNode;
}) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const joined = useServerStore((s) => s.servers.some((server) => server.id === serverId));
  const chosen = useServerStore((s) => s.activeServerId === serverId);
  // The session clears the stores of the previous server in an effect of its own.
  const [ready, setReady] = useState(false);
  useEffect(() => setReady(chosen), [chosen]);
  const failed = useMemberStore((s) => s.statusByServer[serverId] === 'error');
  const allowed = usePermission(serverId, ...(needs ?? []));

  useFocusEffect(
    useCallback(() => {
      if (joined) useServerStore.getState().setActiveServer(serverId);
      else navigation.dispatch(StackActions.popToTop());
    }, [joined, serverId, navigation]),
  );

  let body = children;
  if (!ready || !chosen || !joined) body = <Notice busy />;
  else if (allowed === undefined)
    body = failed ? (
      <Notice
        text={t('common:somethingWentWrong')}
        onRetry={() => void useMemberStore.getState().fetchMembers(serverId, true)}
      />
    ) : (
      <Notice busy />
    );
  else if (needs && !allowed) body = <Notice text={t('noPermission')} />;
  return <View style={styles.page}>{body}</View>;
}

/** Sets the title in the page's header. */
export function useTitle(title: string) {
  const navigation = useNavigation();
  useEffect(() => navigation.setOptions({ title }), [navigation, title]);
}

const useStyles = themed((theme) => ({
  page: { flex: 1, backgroundColor: theme.background },
  notice: { padding: space[5], gap: space[3], alignItems: 'center' },
  noticeText: { color: theme.muted, textAlign: 'center', fontSize: 15 },
}));
