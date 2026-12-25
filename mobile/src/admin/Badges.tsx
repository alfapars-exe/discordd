import { useState } from 'react';
import { FlatList, Pressable, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { uploadBadgeIcon } from '../../../client/src/api/badges';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useBadgeStore } from '../../../client/src/stores/badgeStore';
import type { Badge } from '../../../client/src/types';
import { BADGE_ICONS } from '../../../client/src/utils/badgeIcons';
import { pickPictures } from '../client/pick';
import { ListState } from '../inbox/ListState';
import { Button, Field, Heading, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Segments } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { radius, space, target, themed, useTheme } from '../ui/theme';
import { BadgeIcon, BadgeLook } from './BadgeLook';
import { Leave } from './Leave';
import type { AdminProps } from './sections';
import { useChange, useFreshLoad, useOpenAdmin } from './useAdmin';

const NEW = 'new';
const COLORS = [
  '#5865F2',
  '#57F287',
  '#FEE75C',
  '#EB459E',
  '#ED4245',
  '#FF7B3A',
  '#9B59B6',
  '#1ABC9C',
  '#3498DB',
  '#E91E63',
  '#2ECC71',
  '#E67E22',
  '#95A5A6',
  '#607D8B',
  '#F44336',
  '#00BCD4',
];
const isColor = (text: string) => /^#[0-9a-f]{6}$/i.test(text);

/** The store does not say when it failed; it only never becomes `loaded`. */
export async function loadBadges() {
  await useBadgeStore.getState().fetchBadges();
  return { success: useBadgeStore.getState().loaded };
}

export function Badges({ id }: AdminProps) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const { loading, failed, reload } = useFreshLoad(loadBadges);
  const badges = useBadgeStore((s) => s.badges);
  const open = useOpenAdmin();
  const state = {
    loading,
    error: failed && t('phone:admin.badgesFailed'),
    onRetry: () => void reload(),
  };

  if (id === NEW) return <Editor />;
  if (id) {
    const badge = badges.find((one) => one.id === id);
    if (badge) return <Editor key={id} badge={badge} />;
    return <ListState {...state} empty={t('phone:admin.gone')} />;
  }
  return (
    <FlatList
      data={badges}
      keyExtractor={(badge) => badge.id}
      onRefresh={() => void reload()}
      refreshing={loading && badges.length > 0}
      ListHeaderComponent={
        <View style={styles.form}>
          <Button
            title={t('badgeCreateNew')}
            onPress={() => open('platform-badges', NEW)}
            testID="badge-new"
          />
        </View>
      }
      ListEmptyComponent={<ListState {...state} empty={t('phone:admin.noBadges')} />}
      renderItem={({ item }) => (
        <Row
          title={item.name}
          start={<BadgeLook badge={item} />}
          end={<Icon name="forward" />}
          onPress={() => open('platform-badges', item.id)}
          testID={`badge-${item.id}`}
        />
      )}
    />
  );
}

function Editor({ badge }: { badge?: Badge }) {
  const styles = useStyles();
  const theme = useTheme();
  const { t } = useTranslation('common');
  const confirm = useConfirm();
  const { busy, run } = useChange();
  const { createBadge, updateBadge, deleteBadge } = useBadgeStore();
  const [name, setName] = useState(badge?.name ?? '');
  const [kind, setKind] = useState<Badge['icon_type']>(badge?.icon_type ?? 'builtin');
  const [ready, setReady] = useState(badge?.icon_type === 'builtin' ? badge.icon : 'star');
  const [own, setOwn] = useState(badge?.icon_type === 'custom' ? badge.icon : '');
  const [color1, setColor1] = useState(badge?.color1 ?? '#5865F2');
  const [color2, setColor2] = useState(badge?.color2 ?? '#EB459E');
  const [mixed, setMixed] = useState(!!badge?.color2);
  const [done, setDone] = useState(false);

  const wanted = {
    name: name.trim(),
    icon: kind === 'builtin' ? ready : own,
    icon_type: kind,
    color1,
    color2: mixed ? color2 : null,
  };
  const complete = wanted.name && wanted.icon && isColor(color1) && (!mixed || isColor(color2));

  const upload = async () => {
    const [file] = await pickPictures(1).catch(() => []);
    if (!file) return;
    const answer = await run(() => uploadBadgeIcon(file), {
      failed: 'phone:admin.badgeIconFailed',
    });
    if (answer?.data) setOwn(answer.data.url);
  };
  const save = async () => {
    const saved = await run(
      async () => ({
        success: !!(await (badge ? updateBadge(badge.id, wanted) : createBadge(wanted))),
      }),
      { failed: 'phone:admin.badgeFailed' },
    );
    if (saved) setDone(true);
  };
  const remove = async () => {
    const sure = await confirm({
      title: t('delete'),
      message: t('badgeDeleteConfirm', { name: badge!.name }),
      confirmLabel: t('delete'),
      danger: true,
    });
    if (!sure) return;
    const removed = await run(async () => ({ success: await deleteBadge(badge!.id) }), {
      failed: 'phone:admin.badgeFailed',
    });
    if (removed) setDone(true);
  };
  if (done) return <Leave />;

  return (
    <Page>
      <Heading>{t('badgePreview')}</Heading>
      <View style={styles.form}>
        <BadgeLook badge={{ ...wanted, name: wanted.name || t('badgeNamePlaceholder') }} />
        <Field
          label={t('badgeName')}
          placeholder={t('badgeNamePlaceholder')}
          maxLength={20}
          value={name}
          onChangeText={setName}
          testID="badge-name"
        />
      </View>
      <Heading>{t('badgeIcon')}</Heading>
      <Segments
        value={kind}
        choices={[
          { value: 'builtin', title: t('badgeIconBuiltin') },
          { value: 'custom', title: t('badgeIconCustom') },
        ]}
        onChange={setKind}
        testID="badge-kind"
      />
      {kind === 'builtin' ? (
        <View accessibilityRole="radiogroup" style={styles.choices}>
          {BADGE_ICONS.map(({ key, label }) => (
            <Pressable
              key={key}
              accessibilityRole="radio"
              accessibilityLabel={label}
              accessibilityState={{ checked: ready === key }}
              onPress={() => setReady(key)}
              style={[styles.choice, ready === key && styles.chosen]}
              testID={`badge-icon-${key}`}
            >
              <BadgeIcon name={key} color={theme.title} size={24} />
            </Pressable>
          ))}
        </View>
      ) : (
        <View style={styles.form}>
          <Button
            title={t(own ? 'badgeIconChange' : 'badgeIconUpload')}
            kind="plain"
            busy={busy}
            onPress={() => void upload()}
            testID="badge-upload"
          />
        </View>
      )}
      <SwitchRow
        title={t('badgeGradient')}
        value={mixed}
        onChange={setMixed}
        testID="badge-gradient"
      />
      <ColorField
        label={t(mixed ? 'badgeColorStart' : 'badgeColor')}
        value={color1}
        onChange={setColor1}
        testID="badge-color1"
      />
      {mixed && (
        <ColorField
          label={t('badgeColorEnd')}
          value={color2}
          onChange={setColor2}
          testID="badge-color2"
        />
      )}
      <View style={styles.form}>
        <Button
          title={t(badge ? 'badgeSave' : 'badgeCreate')}
          busy={busy}
          disabled={!complete}
          onPress={() => void save()}
          testID="badge-save"
        />
        {badge && (
          <Button
            title={t('delete')}
            kind="danger"
            disabled={busy}
            onPress={() => void remove()}
            testID="badge-delete"
          />
        )}
      </View>
    </Page>
  );
}

type ColorProps = {
  label: string;
  value: string;
  onChange: (color: string) => void;
  testID: string;
};

function ColorField({ label, value, onChange, testID }: ColorProps) {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  return (
    <>
      <View style={styles.form}>
        <Field
          label={label}
          autoCapitalize="characters"
          autoCorrect={false}
          maxLength={7}
          value={value}
          error={isColor(value) ? undefined : t('admin.colorWrong')}
          onChangeText={onChange}
          testID={testID}
        />
      </View>
      <View accessibilityRole="radiogroup" style={styles.choices}>
        {COLORS.map((color) => {
          const chosen = value.toUpperCase() === color;
          return (
            <Pressable
              key={color}
              accessibilityRole="radio"
              accessibilityLabel={color}
              accessibilityState={{ checked: chosen }}
              onPress={() => onChange(color)}
              style={[styles.choice, chosen && styles.chosen]}
              testID={`${testID}-${color}`}
            >
              <View style={[styles.color, { backgroundColor: color }]} />
            </Pressable>
          );
        })}
      </View>
    </>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  choices: { flexDirection: 'row', flexWrap: 'wrap', paddingHorizontal: space[4] },
  choice: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
    borderWidth: 2,
    borderColor: 'transparent',
    borderRadius: radius.control,
  },
  chosen: { borderColor: theme.primary },
  color: { width: 28, height: 28, borderRadius: 14 },
}));
