import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useNavigation, useRoute, type RouteProp } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { getInvitePreview } from '../../../client/src/api/invites';
import { joinServer } from '../../../client/src/api/servers';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import type { Routes } from '../routes';
import { Avatar } from '../ui/Avatar';
import { Button } from '../ui/controls';
import { Page } from '../ui/Screen';
import { space, themed, type } from '../ui/theme';
import { openServer } from './AddServerScreen';
import { Notice, tell, useTitle } from './shared';

type Preview = NonNullable<Awaited<ReturnType<typeof getInvitePreview>>['data']>;

/** The page an invite link opens. */
export function InviteScreen() {
  const { code } = useRoute<RouteProp<Routes, 'Invite'>>().params;
  return <Invite key={code} code={code} />;
}

function Invite({ code }: { code: string }) {
  const styles = useStyles();
  const { t } = useTranslation('servers');
  const navigation = useNavigation();
  const [preview, setPreview] = useState<Preview | null>();
  const [busy, setBusy] = useState(false);
  useTitle(t('joinServer'));

  useEffect(() => {
    let current = true;
    void getInvitePreview(code).then((res) => current && setPreview(res.data ?? null));
    return () => {
      current = false;
    };
  }, [code]);

  const join = async () => {
    setBusy(true);
    const res = await joinServer(code);
    setBusy(false);
    if (res.data) {
      const { id, name, icon_url } = res.data;
      useServerStore.setState(({ servers }) => ({
        servers: servers.some((one) => one.id === id)
          ? servers
          : [...servers, { id, name, icon_url }],
      }));
      tell(true, t('serverJoined'), '');
      openServer(id);
    } else if (res.error?.includes('already a member')) {
      useToastStore.getState().addToast('info', t('alreadyMember'));
      navigation.goBack();
    } else tell(false, '', t('inviteExpired'));
  };

  if (preview === undefined)
    return (
      <Page>
        <Notice busy />
      </Page>
    );
  return (
    <Page>
      <View style={styles.page}>
        {preview ? (
          <>
            <Text style={styles.text}>{t('inviteJoinTitle')}</Text>
            <Avatar name={preview.server_name} url={preview.server_icon_url} size={88} square />
            <Text accessibilityRole="header" style={styles.name}>
              {preview.server_name}
            </Text>
            <Text style={styles.text}>{t('memberCount', { count: preview.member_count })}</Text>
            <Button title={t('joinInvite')} busy={busy} onPress={join} testID="accept-invite" />
          </>
        ) : (
          <Text style={styles.text}>{t('inviteExpired')}</Text>
        )}
        <Button
          title={t('backToApp')}
          kind="plain"
          onPress={() => navigation.goBack()}
          testID="leave-invite"
        />
      </View>
    </Page>
  );
}

const useStyles = themed((theme) => ({
  page: { padding: space[5], gap: space[4], alignItems: 'center' },
  name: { color: theme.title, fontSize: type.title.size, fontWeight: '800', textAlign: 'center' },
  text: { color: theme.muted, fontSize: 16, textAlign: 'center' },
}));
