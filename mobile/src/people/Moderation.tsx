import { useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import type { APIResponse, MemberWithRoles } from '../../../client/src/types';
import * as memberApi from '../../../client/src/api/members';
import {
  TEMPBAN_PRESETS,
  TIMEOUT_PRESETS,
} from '../../../client/src/components/members/modDurationPresets';
import { useMemberStore } from '../../../client/src/stores/memberStore';
import { useRolesForServer } from '../../../client/src/stores/roleStore';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { hasPermission, Permissions } from '../../../client/src/utils/permissions';
import { Button, Field, Row, SwitchRow } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { Sheet } from '../ui/Sheet';
import { space, themed, useTheme } from '../ui/theme';
import { rankOf } from './access';
import { errorText, useBusy } from './actions';
import { memberName } from './names';

type Props = {
  serverId: string;
  member: MemberWithRoles;
  onClose: () => void;
  /** After a ban: the member is gone. */
  onGone?: () => void;
};

/** Sends one change; the sheet closes when it worked and says why when it did not. */
function useSend(onClose: () => void) {
  const { t } = useTranslation('settings');
  const { busy, run } = useBusy();
  const [error, setError] = useState<string>();
  const send = (
    request: () => Promise<APIResponse<unknown>>,
    { done, after }: { done?: string; after?: () => void } = {},
  ) =>
    run(async () => {
      setError(undefined);
      const answer = await request();
      if (!answer.success) {
        setError(errorText(answer));
        return;
      }
      if (done) useToastStore.getState().addToast('success', t(done));
      onClose();
      after?.();
    });
  return { busy, error, send };
}

export function RolesSheet({ serverId, member, onClose, me }: Props & { me: MemberWithRoles }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const roles = useRolesForServer(serverId);
  const held = member.roles.map(({ id }) => id);
  const [chosen, setChosen] = useState(held);
  const { busy, error, send } = useSend(onClose);
  const admin = hasPermission(me.effective_permissions, Permissions.Admin);
  const offered = roles.filter(
    (role) => !role.is_owner && !role.is_default && role.position < rankOf(me),
  );
  return (
    <Sheet open onClose={onClose} title={t('memberAssignRoles')}>
      {offered.length === 0 && <Text style={styles.text}>{t('common:noRoles')}</Text>}
      {offered.map((role) => (
        <SwitchRow
          key={role.id}
          title={role.name}
          value={chosen.includes(role.id)}
          disabled={
            !held.includes(role.id) &&
            !admin &&
            // eslint-disable-next-line no-bitwise
            (role.permissions & ~me.effective_permissions) !== 0
          }
          onChange={(on) =>
            setChosen((now) => (on ? [...now, role.id] : now.filter((id) => id !== role.id)))
          }
          testID={`role-${role.id}`}
        />
      ))}
      <View style={styles.form}>
        {error && <Problem text={error} />}
        <Button
          title={t('saveChanges')}
          busy={busy}
          disabled={chosen.length === held.length && held.every((id) => chosen.includes(id))}
          onPress={() =>
            void send(
              () => useMemberStore.getState().modifyMemberRoles(serverId, member.id, chosen),
              { done: 'memberRolesSaved' },
            )
          }
          testID="roles-save"
        />
      </View>
    </Sheet>
  );
}

export function NicknameSheet({ serverId, member, onClose }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const [name, setName] = useState(member.nickname ?? '');
  const { busy, error, send } = useSend(onClose);
  return (
    <Sheet open onClose={onClose} title={t('editNickname')}>
      <View style={styles.form}>
        <Field
          label={t('phone:people.nickname')}
          value={name}
          onChangeText={setName}
          placeholder={member.display_name || member.username}
          maxLength={32}
          error={error}
          testID="nickname"
        />
        <Button
          title={t('save')}
          busy={busy}
          onPress={() =>
            void send(() => memberApi.setMemberNickname(serverId, member.id, name.trim()))
          }
          testID="nickname-save"
        />
      </View>
    </Sheet>
  );
}

const REASON_MAX = 512;

export function TimeoutSheet({ serverId, member, onClose }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const [seconds, setSeconds] = useState(TIMEOUT_PRESETS[0]!.seconds);
  const [reason, setReason] = useState('');
  const { busy, error, send } = useSend(onClose);
  return (
    <Sheet open onClose={onClose} title={t('timeoutForUser', { username: memberName(member) })}>
      <Text style={styles.text}>{t('timeoutPickerHint')}</Text>
      {TIMEOUT_PRESETS.map((preset) => (
        <Duration
          key={preset.seconds}
          title={t(preset.labelKey)}
          chosen={seconds === preset.seconds}
          onPress={() => setSeconds(preset.seconds)}
          testID={`duration-${preset.seconds}`}
        />
      ))}
      <View style={styles.form}>
        <Reason value={reason} onChange={setReason} error={error} />
        <Button
          title={t('timeout')}
          kind="danger"
          busy={busy}
          onPress={() =>
            void send(() => memberApi.timeoutMember(serverId, member.id, seconds, reason.trim()), {
              done: 'memberTimeoutApplied',
            })
          }
          testID="timeout-send"
        />
      </View>
    </Sheet>
  );
}

/** For good, or for a while. */
export function BanSheet({ serverId, member, onClose, onGone }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const [seconds, setSeconds] = useState<number>();
  const [reason, setReason] = useState('');
  const { busy, error, send } = useSend(onClose);
  return (
    <Sheet open onClose={onClose} title={t('settings:banMember')}>
      <Text style={styles.text}>{t('confirmBan', { username: memberName(member) })}</Text>
      <Duration
        title={t('settings:banPermanentLabel')}
        chosen={!seconds}
        onPress={() => setSeconds(undefined)}
        testID="duration-0"
      />
      {TEMPBAN_PRESETS.map((preset) => (
        <Duration
          key={preset.seconds}
          title={t(preset.labelKey)}
          chosen={seconds === preset.seconds}
          onPress={() => setSeconds(preset.seconds)}
          testID={`duration-${preset.seconds}`}
        />
      ))}
      <View style={styles.form}>
        <Reason value={reason} onChange={setReason} error={error} />
        <Button
          title={t('ban')}
          kind="danger"
          busy={busy}
          onPress={() =>
            void send(() => memberApi.banMember(serverId, member.id, reason.trim(), seconds), {
              done: 'memberBanned',
              after: onGone,
            })
          }
          testID="ban-send"
        />
      </View>
    </Sheet>
  );
}

function Duration({
  chosen,
  ...row
}: {
  title: string;
  chosen: boolean;
  onPress: () => void;
  testID: string;
}) {
  const theme = useTheme();
  return (
    <Row {...row} selected={chosen} end={chosen && <Icon name="check" color={theme.primary} />} />
  );
}

function Reason({
  value,
  onChange,
  error,
}: {
  value: string;
  onChange: (text: string) => void;
  error?: string;
}) {
  const { t } = useTranslation();
  return (
    <Field
      label={t('phone:people.reason')}
      value={value}
      onChangeText={onChange}
      maxLength={REASON_MAX}
      error={error}
      testID="reason"
    />
  );
}

function Problem({ text }: { text: string }) {
  const styles = useStyles();
  return (
    <Text accessibilityRole="alert" style={styles.error}>
      {text}
    </Text>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  text: { paddingHorizontal: space[4], paddingBottom: space[2], color: theme.text, fontSize: 15 },
  error: { color: theme.danger },
}));
