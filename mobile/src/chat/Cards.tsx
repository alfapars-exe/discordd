import { useCallback, useEffect, useState } from 'react';
import { Image, Pressable, Text, View } from 'react-native';
import { useNavigation } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import { getInvitePreview } from '../../../client/src/api/invites';
import { getLinkPreview } from '../../../client/src/api/linkPreview';
import type { LinkPreview } from '../../../client/src/types';
import { Avatar } from '../ui/Avatar';
import { Button } from '../ui/controls';
import { radius, space, themed } from '../ui/theme';
import { useLoad } from '../ui/useLoad';
import { useOpenLink } from './links';
import { useLook } from './look';
import { Viewer } from './Viewer';

/** An invite to a server; joining happens on its own page. */
export function InviteCard({ code }: { code: string }) {
  const styles = useStyles();
  const { alwaysUnderlineLinks } = useLook();
  const { t } = useTranslation('servers');
  const navigation = useNavigation();
  const { data } = useLoad(useCallback(() => getInvitePreview(code), [code]));
  return (
    <View style={styles.card} testID="invite-card">
      <View style={styles.line}>
        <Avatar
          name={data?.server_name ?? t('inviteFriends')}
          url={data?.server_icon_url}
          size={40}
          square
        />
        <View style={styles.grow}>
          <Text style={[styles.title, alwaysUnderlineLinks && styles.underlined]}>
            {data?.server_name ?? t('inviteFriends')}
          </Text>
          {!!data && (
            <Text style={styles.note}>{t('memberCount', { count: data.member_count })}</Text>
          )}
        </View>
      </View>
      <Button
        title={t('joinInvite')}
        onPress={() => navigation.navigate('Invite', { code })}
        testID="invite-open"
      />
    </View>
  );
}

const known = new Map<string, LinkPreview | null>();

/** What the server found behind a link. */
export function LinkCard({ url, onLongPress }: { url: string; onLongPress: () => void }) {
  const styles = useStyles();
  const openLink = useOpenLink();
  const { alwaysUnderlineLinks } = useLook();
  const [preview, setPreview] = useState(known.get(url));
  const [large, setLarge] = useState(false);
  const [broken, setBroken] = useState(false);

  useEffect(() => {
    if (known.has(url)) return setPreview(known.get(url));
    let wanted = true;
    void getLinkPreview(url).then((res) => {
      if (res.success) known.set(url, res.data ?? null);
      if (wanted) setPreview(res.data);
    });
    return () => {
      wanted = false;
    };
  }, [url]);

  if (!preview || !(preview.title || preview.description || preview.image_url)) return null;
  const image = /^https?:\/\//.test(preview.image_url ?? '') && !broken && preview.image_url!;
  const name = preview.title ?? preview.site_name ?? url;
  return (
    <View style={styles.card} testID="link-card">
      <Pressable
        accessibilityRole="link"
        accessibilityLabel={name}
        onPress={() => openLink(url)}
        onLongPress={onLongPress}
        style={styles.words}
      >
        {!!preview.site_name && <Text style={styles.note}>{preview.site_name}</Text>}
        {!!preview.title && (
          <Text numberOfLines={2} style={[styles.title, alwaysUnderlineLinks && styles.underlined]}>
            {preview.title}
          </Text>
        )}
        {!!preview.description && (
          <Text numberOfLines={3} style={styles.note}>
            {preview.description}
          </Text>
        )}
      </Pressable>
      {!!image && (
        <Pressable
          accessibilityRole="imagebutton"
          accessibilityLabel={name}
          onPress={() => setLarge(true)}
          onLongPress={onLongPress}
          testID="link-picture"
        >
          <Image
            accessibilityIgnoresInvertColors
            source={{ uri: image }}
            style={styles.picture}
            resizeMode="cover"
            onError={() => setBroken(true)}
          />
        </Pressable>
      )}
      {large && !!image && (
        <Viewer
          pictures={[{ key: image, name, source: { uri: image }, link: image }]}
          onClose={() => setLarge(false)}
        />
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  card: {
    marginTop: space[2],
    padding: space[3],
    gap: space[2],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  line: { flexDirection: 'row', alignItems: 'center', gap: space[3] },
  grow: { flex: 1 },
  words: { gap: space[1] },
  title: { color: theme.title, fontSize: 15, fontWeight: '700' },
  underlined: { textDecorationLine: 'underline' },
  note: { color: theme.muted, fontSize: 13 },
  picture: { height: 150, borderRadius: radius.control },
}));
