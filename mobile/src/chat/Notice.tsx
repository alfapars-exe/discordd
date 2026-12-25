import { Text, View } from 'react-native';
import { Button } from '../ui/controls';
import { radius, space, themed } from '../ui/theme';

type Props = {
  text: string;
  detail?: string;
  button?: string | false;
  onPress: () => void;
  testID?: string;
};

/** Why something is not shown, and what can be done about it. */
export function Notice({ text, detail, button, onPress, testID }: Props) {
  const styles = useStyles();
  return (
    <View style={styles.notice}>
      <Text style={styles.note}>{text}</Text>
      {!!detail && <Text style={styles.note}>{detail}</Text>}
      {!!button && (
        <Button kind="plain" title={button} onPress={onPress} testID={testID ?? 'show-message'} />
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  notice: {
    marginTop: space[1],
    padding: space[3],
    gap: space[2],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  note: { color: theme.muted, fontSize: 12 },
}));
