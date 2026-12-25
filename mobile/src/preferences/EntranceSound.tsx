import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { entranceErrorKey } from '../../../client/src/api/entrance';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useEntranceListenerPrefs } from '../../../client/src/hooks/useEntranceListenerPrefs';
import { MAX_ENTRANCE_CLIPS, useEntranceStore } from '../../../client/src/stores/entranceStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import type { EntranceSelection, EntranceSound as Clip } from '../../../client/src/types/entrance';
import {
  DEFAULT_ENTRANCE_PRESET,
  ENTRANCE_THEMES,
  ENTRANCE_WAVEFORMS,
  parseEntrancePreset,
  PRESET_DURATION_MAX_MS,
  PRESET_DURATION_MIN_MS,
  PRESET_PITCH_MAX,
  PRESET_PITCH_MIN,
} from '../../../client/src/utils/entrancePreset';
import { Button, Field, Heading, IconButton, Row, SwitchRow } from '../ui/controls';
import { SelectRow, Slider } from '../ui/inputs';
import { ClipPreview, ClipUploader, PresetPreview } from '../voice/entrance';
import { Form, Note, SyncStatus } from './parts';
import { useRequests } from './requests';

type Requests = ReturnType<typeof useRequests>;
const seconds = (ms: number) => (ms / 1000).toFixed(1);

/** What the others hear when this person joins a voice channel. */
export function EntranceSound() {
  const { t } = useTranslation(['entrance', 'phone', 'settings', 'common']);
  const requests = useRequests();
  const { status, sounds, selections, load, setSelection } = useEntranceStore();
  const servers = useServerStore((s) => s.servers);
  const { prefs, update } = useEntranceListenerPrefs();
  const [added, setAdded] = useState<string[]>([]);
  useEffect(() => {
    if (useEntranceStore.getState().status !== 'ready') void load();
  }, [load]);

  const ofServers = selections.map(({ scope }) => scope).filter((scope) => scope !== 'global');
  const scopes = [...new Set(['global', ...ofServers, ...added])];
  const left = servers.filter(({ id }) => !scopes.includes(id));
  const titleOf = (scope: string) =>
    scope === 'global'
      ? t('scopeGlobal')
      : t('scopeServer', { server: servers.find(({ id }) => id === scope)?.name ?? scope });

  const drop = async (scope: string) => {
    if (ofServers.includes(scope)) {
      const done = await send(requests, t, () => setSelection({ scope, kind: 'none' }));
      if (!done) return;
    }
    setAdded((all) => all.filter((id) => id !== scope));
  };

  return (
    <>
      <Note>{t('intro')}</Note>
      {!!requests.problem && (
        <Note problem testID="entrance-problem">
          {requests.problem}
        </Note>
      )}
      {status === 'loading' && <Note>{t('common:loading')}</Note>}
      {status === 'error' && (
        <>
          <Note problem testID="entrance-load-problem">
            {t('errors.generic')}
          </Note>
          <Form>
            <Button
              title={t('settings:preferencesSync.retry')}
              onPress={() => void load()}
              testID="entrance-retry"
            />
          </Form>
        </>
      )}
      {status === 'ready' && (
        <>
          <Heading>{t('selection')}</Heading>
          {scopes.map((scope) => {
            const saved = selections.find((selection) => selection.scope === scope);
            return (
              <Choice
                // What the server stored replaces what was being chosen.
                key={`${scope}:${saved?.updated_at}`}
                scope={scope}
                title={titleOf(scope)}
                saved={saved}
                clips={sounds}
                requests={requests}
                onDrop={scope === 'global' ? undefined : () => void drop(scope)}
              />
            );
          })}
          {left.length > 0 && (
            <SelectRow
              title={t('addServerOverride')}
              value=""
              choices={left.map(({ id, name }) => ({ value: id, title: name }))}
              onChange={(id) => setAdded((all) => [...all, id])}
              testID="entrance-add"
            />
          )}
          <Heading>{t('library')}</Heading>
          <Note>
            {t('phone:preferences.entranceClips', {
              count: sounds.length,
              limit: MAX_ENTRANCE_CLIPS,
            })}
          </Note>
          {sounds.length === 0 && <Note>{t('noClips')}</Note>}
          {sounds.map((clip) => (
            <ClipRow key={clip.id} clip={clip} requests={requests} />
          ))}
          <ClipUploader />
        </>
      )}
      <Heading>{t('listenerTitle')}</Heading>
      <SyncStatus />
      <SwitchRow
        title={t('listenerEnabled')}
        value={prefs.enabled}
        onChange={(enabled) => update({ enabled })}
        testID="entrance-hear"
      />
      <Slider
        title={t('listenerVolume')}
        value={prefs.volume}
        min={0}
        max={100}
        show={(value) => `${value}%`}
        disabled={!prefs.enabled}
        onDone={(volume) => update({ volume })}
        testID="entrance-volume"
      />
    </>
  );
}

/** Runs one change; says what the server objected to, and whether it was done. */
async function send(
  { run, isCurrent, setProblem }: Requests,
  t: (key: string) => string,
  change: () => Promise<{ success: boolean; code?: string; status?: number }>,
) {
  let done = false;
  await run(t('errors.generic'), async () => {
    const res = await change();
    done = res.success;
    if (!done && isCurrent()) setProblem(t(entranceErrorKey(res)));
  });
  return done;
}

type ChoiceProps = {
  scope: string;
  title: string;
  saved?: EntranceSelection;
  clips: Clip[];
  requests: Requests;
  onDrop?: () => void;
};

function Choice({ scope, title, saved, clips, requests, onDrop }: ChoiceProps) {
  const { t } = useTranslation('entrance');
  const setSelection = useEntranceStore((s) => s.setSelection);
  const [kind, setKind] = useState<'none' | 'clip' | 'preset'>(saved?.kind ?? 'none');
  const [clipId, setClipId] = useState(saved?.sound_id ?? '');
  const [preset, setPreset] = useState(
    parseEntrancePreset(saved?.preset) ?? DEFAULT_ENTRANCE_PRESET,
  );
  const { busy } = requests;
  const complete =
    kind === 'none' ? !!saved : kind === 'preset' || clips.some(({ id }) => id === clipId);

  const save = () =>
    send(requests, t, () =>
      setSelection(
        kind === 'clip'
          ? { scope, kind, sound_id: clipId }
          : kind === 'preset'
          ? { scope, kind, preset }
          : { scope, kind },
      ),
    );

  return (
    <>
      <SelectRow
        title={title}
        value={kind}
        choices={[
          { value: 'none', title: t('none') },
          { value: 'preset', title: t('preset') },
          { value: 'clip', title: t('clip') },
        ]}
        disabled={busy}
        onChange={setKind}
        testID={`entrance-${scope}`}
      />
      {kind === 'clip' &&
        (clips.length ? (
          <SelectRow
            title={t('selectClip')}
            value={clipId}
            choices={clips.map(({ id, name }) => ({ value: id, title: name }))}
            disabled={busy}
            onChange={setClipId}
            testID={`entrance-${scope}-which`}
          />
        ) : (
          <Note>{t('noClips')}</Note>
        ))}
      {kind === 'preset' && (
        <>
          <SelectRow
            title={t('theme')}
            value={preset.theme}
            choices={ENTRANCE_THEMES.map((theme) => ({
              value: theme,
              title: t(`themes.${theme}`),
            }))}
            disabled={busy}
            onChange={(theme) => setPreset({ ...preset, theme })}
            testID={`entrance-${scope}-theme`}
          />
          <SelectRow
            title={t('waveform')}
            value={preset.waveform}
            choices={ENTRANCE_WAVEFORMS.map((waveform) => ({
              value: waveform,
              title: t(`waveforms.${waveform}`),
            }))}
            disabled={busy}
            onChange={(waveform) => setPreset({ ...preset, waveform })}
            testID={`entrance-${scope}-waveform`}
          />
          <Slider
            title={t('pitch')}
            value={preset.pitch}
            min={PRESET_PITCH_MIN}
            max={PRESET_PITCH_MAX}
            show={(value) => (value > 0 ? `+${value}` : String(value))}
            disabled={busy}
            onDone={(pitch) => setPreset({ ...preset, pitch })}
            testID={`entrance-${scope}-pitch`}
          />
          <Slider
            title={t('duration')}
            value={preset.duration_ms}
            min={PRESET_DURATION_MIN_MS}
            max={PRESET_DURATION_MAX_MS}
            step={50}
            show={(value) => t('seconds', { value: seconds(value) })}
            disabled={busy}
            onDone={(duration_ms) => setPreset({ ...preset, duration_ms })}
            testID={`entrance-${scope}-duration`}
          />
          <PresetPreview preset={preset} testID={`entrance-${scope}-preview`} />
        </>
      )}
      <Form>
        <Button
          title={t('save')}
          disabled={busy || !complete}
          onPress={() => void save()}
          testID={`entrance-${scope}-save`}
        />
        {onDrop && (
          <Button
            title={t('removeOverride')}
            kind="plain"
            disabled={busy}
            onPress={onDrop}
            testID={`entrance-${scope}-drop`}
          />
        )}
      </Form>
    </>
  );
}

function ClipRow({ clip, requests }: { clip: Clip; requests: Requests }) {
  const { t } = useTranslation('entrance');
  const confirm = useConfirm();
  const { rename, remove } = useEntranceStore.getState();
  const [name, setName] = useState<string>();
  const { busy } = requests;
  const wanted = name?.trim() ?? '';
  const fits = wanted.length > 0 && [...wanted].length <= 32;

  const save = async () => {
    if (wanted === clip.name || (await send(requests, t, () => rename(clip.id, wanted)))) {
      setName(undefined);
    }
  };
  const erase = async () => {
    const sure = await confirm({
      message: t('deleteConfirm', { name: clip.name }),
      confirmLabel: t('delete'),
      danger: true,
    });
    if (sure) await send(requests, t, () => remove(clip.id));
  };

  if (name !== undefined) {
    return (
      <Form>
        <Field
          label={t('name')}
          value={name}
          onChangeText={setName}
          error={fits ? null : t('errors.nameInvalid')}
          editable={!busy}
          testID="clip-name"
        />
        <Button
          title={t('save')}
          disabled={busy || !fits}
          onPress={() => void save()}
          testID="clip-save"
        />
        <Button title={t('cancel')} kind="plain" onPress={() => setName(undefined)} />
      </Form>
    );
  }
  return (
    <Row
      title={clip.name}
      detail={t('seconds', { value: seconds(clip.duration_ms) })}
      end={
        <>
          <ClipPreview clip={clip} />
          <IconButton
            icon="edit"
            label={t('rename')}
            disabled={busy}
            onPress={() => setName(clip.name)}
            testID={`clip-rename-${clip.id}`}
          />
          <IconButton
            icon="trash"
            label={t('delete')}
            disabled={busy}
            onPress={() => void erase()}
            testID={`clip-delete-${clip.id}`}
          />
        </>
      }
    />
  );
}
