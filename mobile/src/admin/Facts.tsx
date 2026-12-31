import { Text, View } from 'react-native';
import { space, themed } from '../ui/theme';

/** Names and values one under the other; a value can be copied. */
export function Facts({ facts }: { facts: [name: string, value: string | number][] }) {
  const styles = useStyles();
  return (
    <View style={styles.facts}>
      {facts.map(([name, value]) => (
        <View key={name}>
          <Text style={styles.name}>{name}</Text>
          <Text selectable style={styles.value}>
            {value}
          </Text>
        </View>
      ))}
    </View>
  );
}

const useStyles = themed((theme) => ({
  facts: { padding: space[4], gap: space[2] },
  name: { color: theme.muted, fontSize: 13 },
  value: { color: theme.title, fontSize: 16 },
}));
