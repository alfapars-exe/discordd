import { useState } from 'react';
import { Text, View } from 'react-native';
import { Button, Field, SwitchRow } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { space, themed } from '../ui/theme';

type Props = {
  title: string;
  message: string;
  label: string;
  hint: string;
  confirm: string;
  /** Asks this too, with the answer as `checked`. */
  option?: string;
  onConfirm: (reason: string, checked: boolean) => void;
  onClose: () => void;
};

/** "Are you sure" for the actions that take a reason. */
export function ReasonSheet({
  title,
  message,
  label,
  hint,
  confirm,
  option,
  onConfirm,
  onClose,
}: Props) {
  const styles = useStyles();
  const [reason, setReason] = useState('');
  const [checked, setChecked] = useState(false);
  return (
    <Sheet open onClose={onClose} title={title}>
      <View style={styles.form}>
        <Text style={styles.message}>{message}</Text>
        <Field
          label={label}
          placeholder={hint}
          maxLength={500}
          multiline
          value={reason}
          onChangeText={setReason}
          testID="reason"
        />
      </View>
      {option && (
        <SwitchRow title={option} value={checked} onChange={setChecked} testID="reason-option" />
      )}
      <View style={styles.form}>
        <Button
          title={confirm}
          kind="danger"
          onPress={() => {
            onClose();
            onConfirm(reason.trim(), checked);
          }}
          testID="reason-confirm"
        />
      </View>
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  message: { color: theme.text, fontSize: 16 },
}));
