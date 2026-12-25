import { useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useNavigation, usePreventRemove } from '@react-navigation/native';
import { useTranslation } from 'react-i18next';
import {
  createLiveKitInstance,
  deleteLiveKitInstance,
  listLiveKitInstances,
  updateLiveKitInstance,
} from '../../../client/src/api/admin';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import type { LiveKitInstanceAdmin, UpdateLiveKitInstanceRequest } from '../../../client/src/types';
import { ListState } from '../inbox/ListState';
import { Button, Field, Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { Leave } from './Leave';
import { Metrics } from './Metrics';
import type { AdminProps } from './sections';
import { useChange, useFreshLoad, useOpenAdmin } from './useAdmin';

const NEW = 'new';

export function LiveKit({ id }: AdminProps) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const { data, loading, failed, reload } = useFreshLoad(listLiveKitInstances);
  const open = useOpenAdmin();
  const [deleted, setDeleted] = useState(false);
  const error = failed && t('platformInstanceLoadError');

  if (deleted) return <Leave />;
  if (id === NEW) {
    return (
      <Page>
        <InstanceForm />
      </Page>
    );
  }
  const instance = data?.find((one) => one.id === id);
  if (instance) {
    return (
      <Page>
        <Metrics id={instance.id} />
        <InstanceForm key={instance.id} instance={instance} onSaved={() => void reload()} />
        <DeleteInstance
          instance={instance}
          others={data!.filter((one) => one.id !== instance.id)}
          onDeleted={() => setDeleted(true)}
        />
      </Page>
    );
  }
  if (id) {
    return (
      <ListState
        loading={loading}
        error={error}
        empty={t('phone:admin.gone')}
        onRetry={() => void reload()}
      />
    );
  }
  return (
    <FlatList
      data={data ?? []}
      keyExtractor={(one) => one.id}
      ListHeaderComponent={
        <View style={styles.form}>
          <Button
            title={t('platformAddInstance')}
            onPress={() => open('platform', NEW)}
            testID="instance-add"
          />
        </View>
      }
      ListEmptyComponent={
        <ListState
          loading={loading}
          error={error}
          empty={t('platformNoInstances')}
          onRetry={() => void reload()}
        />
      }
      onRefresh={() => void reload()}
      refreshing={loading && !!data?.length}
      renderItem={({ item }) => (
        <Row
          title={item.url}
          detail={
            item.max_servers > 0
              ? t('platformInstanceCapacity', { count: item.server_count, max: item.max_servers })
              : t('platformInstanceCapacityUnlimited', { count: item.server_count })
          }
          end={<Icon name="forward" />}
          onPress={() => open('platform', item.id)}
          testID={`instance-${item.id}`}
        />
      )}
    />
  );
}

/** The key and the secret are never sent to the phone: empty means unchanged. */
function InstanceForm({
  instance,
  onSaved,
}: {
  instance?: LiveKitInstanceAdmin;
  onSaved?: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const navigation = useNavigation();
  const confirm = useConfirm();
  const { busy, run } = useChange();
  const [url, setUrl] = useState(instance?.url ?? '');
  const [cloud, setCloud] = useState(instance?.is_platform_managed ?? true);
  const [key, setKey] = useState('');
  const [secret, setSecret] = useState('');
  const [max, setMax] = useState(String(instance?.max_servers ?? 0));
  const [hetzner, setHetzner] = useState(instance?.hetzner_server_id ?? '');
  const [error, setError] = useState('');
  const [created, setCreated] = useState(false);

  const count = /^\d+$/.test(max.trim()) ? Number(max) : null;
  const before = instance ?? {
    url: '',
    is_platform_managed: true,
    max_servers: 0,
    hetzner_server_id: '',
  };
  const changes: UpdateLiveKitInstanceRequest = {
    ...(url.trim() !== before.url && { url: url.trim() }),
    ...(key.trim() && { api_key: key.trim() }),
    ...(secret.trim() && { api_secret: secret.trim() }),
    ...(count !== null && count !== before.max_servers && { max_servers: count }),
    ...(hetzner.trim() !== (before.hetzner_server_id ?? '') && {
      hetzner_server_id: hetzner.trim(),
    }),
    ...(cloud !== before.is_platform_managed && { is_platform_managed: cloud }),
  };
  const changed = count === null || Object.keys(changes).length > 0;

  usePreventRemove(changed && !created, ({ data }) => {
    void confirm({
      title: t('workspace.unsavedTitle'),
      message: t('workspace.unsavedMessage'),
      confirmLabel: t('workspace.discard'),
      cancelLabel: t('workspace.keepEditing'),
      danger: true,
    }).then((leave) => leave && navigation.dispatch(data.action));
  });

  const save = async () => {
    if (count === null) return setError(t('phone:admin.maxServersWrong'));
    if (!changed) return setError(t('platformNoChanges'));
    if (!url.trim() || (!instance && !(key.trim() && secret.trim()))) {
      return setError(t('phone:admin.instanceRequired'));
    }
    setError('');
    const answer = instance
      ? await run(() => updateLiveKitInstance(instance.id, changes), {
          done: t('platformInstanceUpdated'),
          failed: 'settings:platformInstanceUpdateError',
        })
      : await run(
          () =>
            createLiveKitInstance({
              url: url.trim(),
              api_key: key.trim(),
              api_secret: secret.trim(),
              max_servers: count,
              hetzner_server_id: hetzner.trim() || undefined,
              is_platform_managed: cloud,
            }),
          { done: t('platformInstanceCreated'), failed: 'settings:platformInstanceCreateError' },
        );
    if (!answer) return;
    setKey('');
    setSecret('');
    if (instance) onSaved?.();
    else setCreated(true);
  };
  // Only after the page may be left without asking.
  if (created) return <Leave />;

  return (
    <>
      <Heading>{t(instance ? 'platformEditInstance' : 'platformAddInstance')}</Heading>
      <SelectRow
        title={t('phone:admin.instanceType')}
        value={cloud}
        choices={[
          { value: true, title: t('phone:admin.cloud'), detail: t('phone:admin.cloudHint') },
          {
            value: false,
            title: t('phone:admin.selfHosted'),
            detail: t('phone:admin.selfHostedHint'),
          },
        ]}
        onChange={setCloud}
        testID="instance-type"
      />
      <View style={styles.form}>
        <Field
          label={t('platformInstanceUrl')}
          placeholder={t('platformInstanceUrlPlaceholder')}
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
          value={url}
          onChangeText={setUrl}
          testID="instance-url"
        />
        <Field
          label={t('platformInstanceApiKey')}
          placeholder={t(
            instance ? 'platformCredentialsHint' : 'platformInstanceApiKeyPlaceholder',
          )}
          autoCapitalize="none"
          autoComplete="off"
          autoCorrect={false}
          secureTextEntry
          value={key}
          onChangeText={setKey}
          testID="instance-key"
        />
        <Field
          label={t('platformInstanceApiSecret')}
          placeholder={t(
            instance ? 'platformCredentialsHint' : 'platformInstanceApiSecretPlaceholder',
          )}
          autoCapitalize="none"
          autoComplete="off"
          autoCorrect={false}
          secureTextEntry
          value={secret}
          onChangeText={setSecret}
          testID="instance-secret"
        />
        <Field
          label={`${t('platformInstanceMaxServers')} (${t('platformInstanceMaxServersHint')})`}
          keyboardType="number-pad"
          value={max}
          onChangeText={setMax}
          testID="instance-max"
        />
        <Field
          label={t('platformHetznerServerId')}
          placeholder={t('platformHetznerServerIdPlaceholder')}
          keyboardType="number-pad"
          value={hetzner}
          onChangeText={setHetzner}
          testID="instance-hetzner"
        />
        <Text style={styles.hint}>{t('platformHetznerServerIdHint')}</Text>
        {!!error && (
          <Text accessibilityRole="alert" style={styles.error}>
            {error}
          </Text>
        )}
        <Button
          title={t(instance ? 'common:save' : 'platformAddInstance')}
          busy={busy}
          onPress={() => void save()}
          testID="instance-save"
        />
      </View>
    </>
  );
}

function DeleteInstance({
  instance,
  others,
  onDeleted,
}: {
  instance: LiveKitInstanceAdmin;
  others: LiveKitInstanceAdmin[];
  onDeleted: () => void;
}) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const { busy, run } = useChange();
  const [target, setTarget] = useState('');
  const [error, setError] = useState('');
  const used = instance.server_count > 0;

  const remove = async () => {
    if (used && !target) return setError(t('platformMigrateTargetRequired'));
    setError('');
    const sure = await confirm({
      title: t('platformDeleteInstance'),
      message: used
        ? t('platformDeleteMigrateConfirm', { count: instance.server_count })
        : t('platformDeleteDesc'),
      confirmLabel: t('platformDeleteInstance'),
      danger: true,
    });
    if (!sure) return;
    const done = await run(() => deleteLiveKitInstance(instance.id, used ? target : undefined), {
      done: t('platformInstanceDeleted'),
      failed: 'settings:platformInstanceDeleteError',
    });
    if (done) onDeleted();
  };

  return (
    <>
      <Heading>{t('dangerZone')}</Heading>
      <View style={styles.form}>
        <Text style={styles.hint}>{t('platformDeleteDesc')}</Text>
      </View>
      {used && (
        <SelectRow
          title={t('platformMigrateTarget')}
          value={target}
          choices={[
            { value: '', title: t('platformSelectTarget') },
            ...others.map((one) => ({ value: one.id, title: one.url })),
          ]}
          onChange={setTarget}
          testID="instance-target"
        />
      )}
      <View style={styles.form}>
        {!!error && (
          <Text accessibilityRole="alert" style={styles.error}>
            {error}
          </Text>
        )}
        <Button
          title={t('platformDeleteInstance')}
          kind="danger"
          busy={busy}
          onPress={() => void remove()}
          testID="instance-delete"
        />
      </View>
    </>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  hint: { color: theme.muted },
  error: { color: theme.danger },
}));
