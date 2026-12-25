import { useCallback, useEffect, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  getProfileShowcase,
  saveProfileShowcase,
  type ProfileLink,
  type ProfileShowcase,
  type ProfileWidget,
  type ProfileWidgetType,
} from '../../../../client/src/api/profile';
import { useServerStore } from '../../../../client/src/stores/serverStore';
import { useToastStore } from '../../../../client/src/stores/toastStore';
import { contrastRatio } from '../../../../client/src/utils/cosmeticContrast';
import { Button, Field, Heading, SwitchRow } from '../../ui/controls';
import { Segments, SelectRow } from '../../ui/inputs';
import { radius, space, themed } from '../../ui/theme';
import { gradient } from '../cosmetics/art';
import { useDraft, useLoad, useOwner, useTask } from '../hooks';
import { ExactField, Form, Note } from '../parts';
import { ColorField, isColor } from './ColorField';

const types: ProfileWidgetType[] = [
  'favorite_game',
  'liked_games',
  'rotation_games',
  'wishlist',
  'game_link',
];
const MOST = 12;

function isWebLink(text: string) {
  try {
    const url = new URL(text.trim());
    return /^https?:$/.test(url.protocol) && !!url.hostname && !url.username && !url.password;
  } catch {
    return false;
  }
}
const isWhole = (link: ProfileLink) => !!link.label.trim() && isWebLink(link.url);
const games = (widget: ProfileWidget) =>
  (widget.items ?? []).map((item) => item.trim()).filter(Boolean);

/** The board on one's profile: one for everywhere, and one for each server if wanted. */
export function Showcase() {
  const { t } = useTranslation('settings');
  const servers = useServerStore((s) => s.servers);
  const [chosen, setChosen] = useState('');
  const [locked, setLocked] = useState(false);
  // A server that was left is no longer in the list.
  const scope = servers.some(({ id }) => id === chosen) ? chosen : '';
  return (
    <>
      <SelectRow
        title={t('profileShowcase')}
        value={scope}
        choices={[
          { value: '', title: t('profileScopeGlobal') },
          ...servers.map(({ id, name }) => ({
            value: id,
            title: t('profileScopeServer', { name }),
          })),
        ]}
        onChange={setChosen}
        disabled={locked}
        testID="showcase-scope"
      />
      <Editor key={scope} scope={scope || null} onLock={setLocked} />
    </>
  );
}

function Editor({ scope, onLock }: { scope: string | null; onLock: (locked: boolean) => void }) {
  const { t } = useTranslation('settings');
  const toast = useToastStore((s) => s.addToast);
  const owner = useOwner();
  const load = useCallback(
    (expectedUserId: string, isCurrent: () => boolean) =>
      getProfileShowcase(scope, { expectedUserId, isCurrent }),
    [scope],
  );
  const { data: saved, setData: setSaved, loading, failed, refresh } = useLoad(load);
  const [edit, setEdit] = useState<ProfileShowcase>();
  const [conflict, setConflict] = useState(false);
  const [checked, setChecked] = useState(false);
  const [busy, run] = useTask();

  const changed = !!edit && JSON.stringify(edit) !== JSON.stringify(saved);
  useDraft(changed || busy);
  useEffect(() => onLock(changed || busy), [onLock, changed, busy]);

  const retry = (
    <Button
      title={t('common:errorBoundary.retry')}
      kind="plain"
      busy={loading}
      onPress={() => void refresh()}
      testID="showcase-retry"
    />
  );
  if (!saved) {
    return (
      <Form>
        {failed && !loading ? (
          <>
            <Note tone="error" testID="showcase-error">
              {t('profileShowcaseLoadError')}
            </Note>
            {retry}
          </>
        ) : (
          <Note>{t('loading')}</Note>
        )}
      </Form>
    );
  }

  const draft = edit ?? saved;
  const { widgets, links, theme } = draft;
  const change = (part: Partial<ProfileShowcase>) => setEdit({ ...draft, ...part });
  const changeWidget = (index: number, part: Partial<ProfileWidget>) =>
    change({ widgets: widgets.map((one, at) => (at === index ? { ...one, ...part } : one)) });
  const changeLink = (index: number, part: Partial<ProfileLink>) =>
    change({ links: links.map((one, at) => (at === index ? { ...one, ...part } : one)) });
  const move = (index: number, by: number) => {
    const next = [...widgets];
    next.splice(index + by, 0, ...next.splice(index, 1));
    change({ widgets: next });
  };
  const discard = () => {
    setEdit(undefined);
    setConflict(false);
    setChecked(false);
  };

  const save = () =>
    run(async () => {
      setChecked(true);
      if (!links.every(isWhole)) {
        toast('error', t('profileShowcaseSaveError'));
        return;
      }
      const result = await saveProfileShowcase(
        { ...draft, widgets: widgets.map((one) => ({ ...one, items: games(one) })) },
        saved.version,
        scope,
        { expectedUserId: owner.id, isCurrent: owner.current },
      );
      if (!owner.current()) return;
      if (result.success && result.data) {
        setSaved(result.data);
        // What was typed meanwhile is still to be saved.
        setEdit((now) => (now === edit ? undefined : now));
        setConflict(false);
        setChecked(false);
        toast('success', t('profileShowcaseSaved'));
      } else if (result.code === 'VERSION_CONFLICT') {
        toast('error', t('profileShowcaseConflict'));
        setConflict(true);
        await refresh();
      } else {
        toast('error', t('profileShowcaseSaveError'));
      }
    });

  return (
    <>
      <Form>
        <Preview showcase={draft} />
        <Note>{t('profileAllFree')}</Note>
        <Field
          label={t('profileWatching')}
          value={draft.watching ?? ''}
          onChangeText={(watching) => change({ watching })}
          maxLength={80}
          testID="watching"
        />
        <Note>{t('profileThemeColors')}</Note>
        <ColorField
          label={`${t('profileThemeColors')} 1`}
          value={theme.primary}
          onChange={(primary) => change({ theme: { ...theme, primary } })}
          testID="theme-primary"
        />
        <ColorField
          label={`${t('profileThemeColors')} 2`}
          value={theme.secondary}
          onChange={(secondary) => change({ theme: { ...theme, secondary } })}
          testID="theme-secondary"
        />
      </Form>

      <Heading>{t('profileWidgetLibrary')}</Heading>
      <Form>
        {types.map((type) => (
          <Button
            key={type}
            title={`+ ${t(`profileWidget_${type}`)}`}
            kind="plain"
            disabled={widgets.length >= MOST}
            onPress={() =>
              change({
                widgets: [
                  ...widgets,
                  {
                    id: crypto.randomUUID(),
                    type,
                    title: t(`profileWidget_${type}`),
                    items: [],
                  },
                ],
              })
            }
            testID={`add-${type}`}
          />
        ))}
      </Form>
      {widgets.map((widget, index) => {
        const name = widget.title || t(`profileWidget_${widget.type}`);
        return (
          <Form key={widget.id}>
            <Field
              label={t('profileWidgetTitle')}
              value={widget.title ?? ''}
              onChangeText={(title) => changeWidget(index, { title })}
              testID={`widget-title-${index}`}
            />
            <Field
              label={t('profileWidgetItems')}
              value={(widget.items ?? []).join(',')}
              onChangeText={(text) => changeWidget(index, { items: text.split(',') })}
              testID={`widget-items-${index}`}
            />
            {widget.type === 'game_link' && (
              <ExactField
                label={t('profileLinkUrl')}
                value={widget.url ?? ''}
                placeholder="https://"
                keyboardType="url"
                onChangeText={(url) => changeWidget(index, { url })}
                testID={`widget-url-${index}`}
              />
            )}
            <Button
              title={t('profileWidgetMoveUp', { name })}
              kind="plain"
              disabled={index === 0}
              onPress={() => move(index, -1)}
              testID={`widget-up-${index}`}
            />
            <Button
              title={t('profileWidgetMoveDown', { name })}
              kind="plain"
              disabled={index === widgets.length - 1}
              onPress={() => move(index, 1)}
              testID={`widget-down-${index}`}
            />
            <Button
              title={t('common:remove')}
              kind="plain"
              onPress={() => change({ widgets: widgets.filter((one) => one !== widget) })}
              testID={`widget-remove-${index}`}
            />
          </Form>
        );
      })}

      <Heading>{t('profileManualLink')}</Heading>
      <Form>
        <Button
          title={`+ ${t('profileManualLink')}`}
          kind="plain"
          disabled={links.length >= MOST}
          onPress={() =>
            change({
              links: [
                ...links,
                { id: crypto.randomUUID(), label: '', url: 'https://', visible: true },
              ],
            })
          }
          testID="add-link"
        />
      </Form>
      {links.map((link, index) => (
        <View key={link.id}>
          <Form>
            <Field
              label={t('profileLinkLabel')}
              value={link.label}
              onChangeText={(label) => changeLink(index, { label })}
              error={checked && !link.label.trim() ? t('phone:account.linkLabelRule') : null}
              testID={`link-label-${index}`}
            />
            <ExactField
              label={t('profileLinkUrl')}
              value={link.url}
              keyboardType="url"
              onChangeText={(url) => changeLink(index, { url })}
              error={checked && !isWebLink(link.url) ? t('phone:account.linkRule') : null}
              testID={`link-url-${index}`}
            />
          </Form>
          <SwitchRow
            title={t('profileLinkVisible')}
            value={link.visible}
            onChange={(visible) => changeLink(index, { visible })}
            testID={`link-visible-${index}`}
          />
          <Form>
            <Button
              title={t('common:remove')}
              kind="plain"
              onPress={() => change({ links: links.filter((one) => one !== link) })}
              testID={`link-remove-${index}`}
            />
          </Form>
        </View>
      ))}

      <Form>
        {conflict ? (
          <>
            <Note tone="error" testID="showcase-conflict">
              {t('profileShowcaseConflict')}
            </Note>
            {loading || failed ? (
              retry
            ) : (
              <Button
                title={t('profileShowcaseOverwrite')}
                kind="danger"
                busy={busy}
                onPress={() => void save()}
                testID="showcase-overwrite"
              />
            )}
            <Button
              title={t('profileShowcaseDiscardDraft')}
              kind="plain"
              disabled={busy || loading}
              onPress={discard}
              testID="showcase-discard"
            />
          </>
        ) : (
          <>
            {changed && <Note>{t('unsavedChanges')}</Note>}
            <Button
              title={t('saveChanges')}
              busy={busy}
              disabled={!changed || !isColor(theme.primary) || !isColor(theme.secondary)}
              onPress={() => void save()}
              testID="showcase-save"
            />
            {changed && (
              <Button
                title={t('cancel')}
                kind="plain"
                disabled={busy}
                onPress={discard}
                testID="showcase-cancel"
              />
            )}
          </>
        )}
      </Form>
    </>
  );
}

type Tab = 'board' | 'activity' | 'wishlist';

function Preview({ showcase }: { showcase: ProfileShowcase }) {
  const { t } = useTranslation('settings');
  const styles = useStyles();
  const [tab, setTab] = useState<Tab>('board');
  const color = (value: string, usual: string) => (value && isColor(value) ? value : usual);
  const primary = color(showcase.theme.primary, '#17181c');
  const secondary = color(showcase.theme.secondary, '#0f1012');
  const against = (text: string) =>
    Math.min(contrastRatio(text, primary), contrastRatio(text, secondary));
  const text = { color: against('#ffffff') >= against('#000000') ? '#ffffff' : '#000000' };
  const widgets = showcase.widgets.filter(({ type }) => tab !== 'wishlist' || type === 'wishlist');
  const links = showcase.links.filter(({ visible }) => visible);
  return (
    <>
      <Note>{t('profileLivePreview')}</Note>
      <Segments
        value={tab}
        choices={(['board', 'activity', 'wishlist'] as const).map((value) => ({
          value,
          title: t(`profileTab_${value}`),
        }))}
        onChange={setTab}
        testID="showcase-tab"
      />
      <View style={[styles.board, gradient([primary, secondary], 145)]} testID="showcase-preview">
        {tab === 'activity' ? (
          <Text style={text}>{showcase.watching || t('profileNoActivity')}</Text>
        ) : (
          widgets.map((widget) => (
            <View key={widget.id}>
              <Text style={[styles.title, text]}>
                {widget.title || t(`profileWidget_${widget.type}`)}
              </Text>
              {games(widget).length > 0 && <Text style={text}>{games(widget).join(', ')}</Text>}
              {!!widget.url && <Text style={text}>{widget.url}</Text>}
            </View>
          ))
        )}
        {links.map((link) => (
          <Text key={link.id} style={[styles.link, text]}>
            {link.label || link.url}
          </Text>
        ))}
      </View>
      <Note>
        {`${showcase.widgets.length} ${t('profileWidgets')} · ${links.length} ${t('profileLinks')}`}
      </Note>
    </>
  );
}

const useStyles = themed(() => ({
  board: { minHeight: 120, padding: space[4], gap: space[3], borderRadius: radius.panel },
  title: { fontSize: 16, fontWeight: '700' },
  link: { textDecorationLine: 'underline' },
}));
