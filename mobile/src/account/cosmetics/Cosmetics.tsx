import { useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { cosmeticsErrorKey } from '../../../../client/src/api/cosmetics';
import { useCosmeticsViewPrefs } from '../../../../client/src/hooks/useCosmeticsViewPrefs';
import { useReducedMotion } from '../../../../client/src/hooks/useReducedMotion';
import { useThemeBackground } from '../../../../client/src/hooks/useThemeBackground';
import { useAuthStore } from '../../../../client/src/stores/authStore';
import { useCosmeticsStore } from '../../../../client/src/stores/cosmeticsStore';
import { useServerStore } from '../../../../client/src/stores/serverStore';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import type {
  CosmeticItem,
  CosmeticSlots,
  CosmeticType,
  EquippedCosmetic,
  MyCosmetics,
} from '../../../../client/src/types/cosmetics';
import {
  COSMETIC_TYPES,
  EMPTY_SLOTS,
  nameStyleOf,
  themeOf,
} from '../../../../client/src/utils/cosmetics';
import { nameStyleReadable } from '../../../../client/src/utils/cosmeticContrast';
import { formatDate } from '../../../../client/src/utils/dateFormat';
import { Button, Heading, Row, SwitchRow } from '../../ui/controls';
import { Icon } from '../../ui/Icon';
import { SelectRow } from '../../ui/inputs';
import { Sheet } from '../../ui/Sheet';
import { radius, space, themed, useTheme } from '../../ui/theme';
import { useDraft, useTask } from '../hooks';
import { Form, Note } from '../parts';
import { Effect, FramedAvatar, gradient, Nameplate, StyledName } from './art';
import { ProfileCard } from './ProfileCard';

const EVERYWHERE = 'global';

function useItemName() {
  const { t } = useTranslation('cosmetics');
  return (item: CosmeticItem | undefined, id: string) => {
    if (!item) return id;
    return item.server_id === null
      ? t(`builtin.${item.id}`, { defaultValue: item.name })
      : item.name;
  };
}

/** What one wears, everywhere or in one server, and what one sees of others. */
export function Cosmetics() {
  const { t } = useTranslation('cosmetics');
  const toast = useToastStore((s) => s.addToast);
  const { mine, mineStatus, loadMine, setPlainServer } = useCosmeticsStore();
  const servers = useServerStore((s) => s.servers);
  const still = useReducedMotion();
  const { prefs, update } = useCosmeticsViewPrefs();
  const nameOf = useItemName();
  const [chosen, setChosen] = useState(EVERYWHERE);
  const [locked, setLocked] = useState(false);
  const [busy, run] = useTask();
  useEffect(() => void loadMine(), [loadMine]);

  // A server that was left is no longer in the list.
  const scope = servers.some(({ id }) => id === chosen) ? chosen : EVERYWHERE;
  const setPlain = (plain: boolean) =>
    run(async () => {
      const result = await setPlainServer(scope, plain);
      if (!result.success) toast('error', t(cosmeticsErrorKey(result)));
    });

  return (
    <>
      <Form>
        <Note>{t('subtitle')}</Note>
        {still && <Note>{t('reducedMotionNote')}</Note>}
      </Form>
      <SelectRow
        title={t('scope')}
        value={scope}
        choices={[
          { value: EVERYWHERE, title: t('scopeGlobal') },
          ...servers.map(({ id, name }) => ({
            value: id,
            title: t('scopeServer', { server: name }),
          })),
        ]}
        onChange={setChosen}
        disabled={locked}
        testID="cosmetics-scope"
      />
      {scope !== EVERYWHERE && (
        <>
          <Form>
            <Note>{t('scopeHint')}</Note>
          </Form>
          <SwitchRow
            title={t('plainHere')}
            detail={t('plainHereHint')}
            value={!!mine?.plain_server_ids.includes(scope)}
            disabled={!mine || busy}
            onChange={(plain) => void setPlain(plain)}
            testID="plain-here"
          />
        </>
      )}

      {mine ? (
        <Editor key={scope} scope={scope} mine={mine} onLock={setLocked} />
      ) : (
        <Form>
          {mineStatus === 'error' ? (
            <>
              <Note tone="error" testID="cosmetics-error">
                {t('phone:account.cosmeticsNotLoaded')}
              </Note>
              <Button
                title={t('common:errorBoundary.retry')}
                kind="plain"
                onPress={() => void loadMine()}
                testID="cosmetics-retry"
              />
            </>
          ) : (
            <Note>{t('common:loading')}</Note>
          )}
        </Form>
      )}

      <Heading>{t('viewerTitle')}</Heading>
      <SwitchRow
        title={t('viewerPlain')}
        detail={t('viewerPlainHint')}
        value={prefs.plain}
        onChange={(plain) => update({ plain })}
        testID="plain-view"
      />

      {!!mine?.grants.length && <Heading>{t('grantsTitle')}</Heading>}
      {mine?.grants.map((grant) => {
        const item = mine.items.find(({ id }) => id === grant.item_id);
        const server = servers.find(({ id }) => id === grant.server_id)?.name ?? grant.server_id;
        const by = grant.granted_by;
        return (
          <Form key={`${grant.server_id}/${grant.item_id}`}>
            <Note testID={`grant-${grant.item_id}`}>
              {[
                nameOf(item, grant.item_id),
                server,
                by
                  ? t('grantedBy', { name: by.display_name || by.username })
                  : t('grantedByDeleted'),
                grant.reason,
                formatDate(grant.granted_at),
              ]
                .filter(Boolean)
                .join(' · ')}
            </Note>
          </Form>
        );
      })}
    </>
  );
}

type EditorProps = { scope: string; mine: MyCosmetics; onLock: (locked: boolean) => void };

function Editor({ scope, mine, onLock }: EditorProps) {
  const { t } = useTranslation('cosmetics');
  const styles = useStyles();
  const theme = useTheme();
  const user = useAuthStore((s) => s.user);
  const toast = useToastStore((s) => s.addToast);
  const equip = useCosmeticsStore((s) => s.equip);
  const nameOf = useItemName();
  const background = useThemeBackground();
  const [draft, setDraft] = useState<Partial<Record<CosmeticType, string | null>>>({});
  const [open, setOpen] = useState<CosmeticType>();
  const [busy, run] = useTask();

  const everywhere = mine.equipped.global;
  const worn = scope === EVERYWHERE ? everywhere : mine.equipped.servers[scope] ?? EMPTY_SLOTS;
  const itemOf = (id: string | null) => mine.items.find((item) => item.id === id);
  const wornId = (type: CosmeticType) => worn[type]?.item_id ?? null;
  const idOf = (type: CosmeticType) => {
    const picked = draft[type];
    return picked === undefined ? wornId(type) : picked;
  };
  const changed = COSMETIC_TYPES.filter((type) => idOf(type) !== wornId(type));
  useDraft(changed.length > 0 || busy);
  const locked = changed.length > 0 || busy;
  useEffect(() => onLock(locked), [onLock, locked]);
  if (!user) return null;

  const shown: CosmeticSlots = {};
  for (const type of COSMETIC_TYPES) {
    const id = idOf(type);
    // An empty place in a server takes what is worn everywhere.
    shown[type] = asWorn(itemOf(id)) ?? (id ? worn[type] : everywhere[type]);
    if (!id && scope === EVERYWHERE) delete shown[type];
  }

  const save = () =>
    run(async () => {
      const slots = Object.fromEntries(changed.map((type) => [type, idOf(type)]));
      const result = await equip({ scope, slots });
      if (result.success) {
        setDraft({});
        toast('success', t('saved'));
      } else {
        toast('error', t(cosmeticsErrorKey(result)));
      }
    });

  const name = user.display_name || user.username;
  const avatar = { name, url: user.avatar_url };
  const items = mine.items.filter(
    ({ type, server_id: server }) => type === open && (server === null || server === scope),
  );
  const describe = (item: CosmeticItem) => {
    const style = nameStyleOf(asWorn(item));
    return [
      item.server_id && t('serverItemBadge'),
      item.animated && t('animated'),
      style && !nameStyleReadable(style.stops, background) && t('lightThemeNote'),
    ]
      .filter(Boolean)
      .join(' · ');
  };
  const check = <Icon name="check" color={theme.primary} />;

  return (
    <>
      <Heading>{t('equipped')}</Heading>
      {COSMETIC_TYPES.map((type) => {
        const id = idOf(type);
        return (
          <Row
            key={type}
            title={t(`types.${type}`)}
            detail={id ? nameOf(itemOf(id), id) : t('none')}
            end={<Icon name="forward" />}
            disabled={busy}
            onPress={() => setOpen(type)}
            testID={`cosmetic-${type}`}
          />
        );
      })}
      <Sheet open={!!open} onClose={() => setOpen(undefined)} title={open && t(`types.${open}`)}>
        {open &&
          [undefined, ...items].map((item) => {
            const id = item?.id ?? null;
            const selected = id === idOf(open);
            return (
              <Row
                key={id}
                title={item ? nameOf(item, item.id) : t('none')}
                detail={item && describe(item)}
                start={<Sample type={open} item={item} {...avatar} />}
                selected={selected}
                end={selected && check}
                onPress={() => {
                  setDraft((now) => ({ ...now, [open]: id }));
                  setOpen(undefined);
                }}
                testID={`cosmetic-item-${id ?? 'none'}`}
              />
            );
          })}
      </Sheet>
      <Form>
        {locked && <Note>{t('settings:unsavedChanges')}</Note>}
        <Button
          title={t('save')}
          busy={busy}
          disabled={!changed.length}
          onPress={() => void save()}
          testID="cosmetics-save"
        />
        {!!changed.length && (
          <Button
            title={t('reset')}
            kind="plain"
            disabled={busy}
            onPress={() => setDraft({})}
            testID="cosmetics-reset"
          />
        )}
      </Form>

      <Heading>{t('preview')}</Heading>
      <Form>
        <ProfileCard
          username={user.username}
          displayName={user.display_name}
          avatarUrl={user.avatar_url}
          animatedAvatarUrl={user.avatar_animated_url}
          bannerUrl={user.banner_url}
          animatedBannerUrl={user.banner_animated_url}
          accentColor={user.accent_color}
          bio={user.bio}
          pronouns={user.pronouns}
          customStatus={user.custom_status}
          cosmetics={shown}
        />
        <View style={styles.row}>
          <Nameplate item={shown.nameplate} />
          <FramedAvatar {...avatar} size={32} frame={shown.avatar_frame} />
          <Text style={styles.text}>{name}</Text>
        </View>
        <View style={styles.row}>
          <FramedAvatar {...avatar} size={32} frame={shown.avatar_frame} />
          <View>
            <StyledName name={name} item={shown.name_style} />
            <Text style={styles.text}>{t('previewMessage')}</Text>
          </View>
        </View>
      </Form>
    </>
  );
}

const asWorn = (item?: CosmeticItem): EquippedCosmetic | undefined =>
  item && { item_id: item.id, format: item.format, animated: item.animated, asset: item.asset };

/** A small picture of the item, beside its name. */
function Sample({
  type,
  item,
  name,
  url,
}: {
  type: CosmeticType;
  item?: CosmeticItem;
  name: string;
  url: string | null;
}) {
  const styles = useStyles();
  const worn = asWorn(item);
  if (type === 'avatar_frame') {
    return (
      <View style={styles.framed}>
        <FramedAvatar name={name} url={url} size={40} frame={worn} />
      </View>
    );
  }
  const theme = type === 'profile_theme' ? themeOf(worn) : null;
  return (
    <View style={[styles.sample, theme && gradient(theme.gradient, theme.angle)]}>
      {type === 'nameplate' && <Nameplate item={worn} />}
      {type === 'profile_effect' && <Effect item={worn} />}
      {type === 'name_style' && <StyledName name={name} item={worn} />}
    </View>
  );
}

const useStyles = themed((theme) => ({
  row: {
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[3],
    padding: space[3],
    overflow: 'hidden',
    borderRadius: radius.control,
    backgroundColor: theme.raised,
  },
  text: { color: theme.text, fontSize: 15 },
  framed: { padding: space[2] },
  sample: {
    width: 96,
    height: 44,
    overflow: 'hidden',
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: radius.control,
    backgroundColor: theme.surface,
  },
}));
