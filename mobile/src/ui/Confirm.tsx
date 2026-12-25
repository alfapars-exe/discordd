import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useConfirmStore } from '../../../client/src/stores/confirmStore';
import { Button } from './controls';
import { Sheet } from './Sheet';
import { space, themed } from './theme';

/** The one "are you sure" of the app; ask with the web client's useConfirm(). */
export function Confirm() {
  const styles = useStyles();
  const { t } = useTranslation('common');
  const options = useConfirmStore((s) => s.options);
  const confirm = useConfirmStore((s) => s.confirm);
  const cancel = useConfirmStore((s) => s.cancel);
  return (
    <Sheet open={!!options} onClose={cancel} title={options?.title ?? t('confirm')}>
      <Text style={styles.text}>{options?.message}</Text>
      <View style={styles.buttons}>
        <Button
          title={options?.confirmLabel ?? t('confirm')}
          kind={options?.danger ? 'danger' : 'primary'}
          onPress={confirm}
          testID="confirm-yes"
        />
        <Button
          title={options?.cancelLabel ?? t('cancel')}
          kind="plain"
          onPress={cancel}
          testID="confirm-no"
        />
      </View>
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  text: { paddingHorizontal: space[4], color: theme.text, fontSize: 16 },
  buttons: { padding: space[4], gap: space[2] },
}));
