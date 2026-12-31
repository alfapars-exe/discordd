import { Pressable, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Icon } from '../../ui/Icon';
import { target, themed } from '../../ui/theme';
import { ExactField } from '../parts';

/** The colours the web client offers. */
const presets =
  '1abc9c 2ecc71 3498db 9b59b6 e91e63 f1c40f e67e22 e74c3c 95a5a6 607d8b 11806a 1f8b4c 206694 71368a ad1457 c27c0e a84300 992d22 979c9f 546e7a'
    .split(' ')
    .map((color) => `#${color}`);

/** Empty stands for no colour of one's own. */
export const isColor = (value: string) => value === '' || /^#[0-9a-f]{6}$/.test(value);

type Props = { label: string; value: string; onChange: (value: string) => void; testID: string };

export function ColorField({ label, value, onChange, testID }: Props) {
  const { t } = useTranslation();
  const styles = useStyles();
  return (
    <View style={styles.all}>
      <ExactField
        label={label}
        value={value}
        placeholder="#rrggbb"
        maxLength={7}
        onChangeText={(text) => onChange(text.trim().toLowerCase())}
        error={isColor(value) ? null : t('phone:account.colorRule')}
        testID={testID}
      />
      <View style={styles.presets}>
        {presets.map((color) => (
          <Pressable
            key={color}
            accessibilityRole="button"
            accessibilityLabel={`${label} ${color}`}
            accessibilityState={{ selected: color === value }}
            onPress={() => onChange(color)}
            style={styles.touch}
            testID={`${testID}-${color.slice(1)}`}
          >
            <View style={[styles.dot, { backgroundColor: color }]}>
              {color === value && <Icon name="check" color="#ffffff" size={18} />}
            </View>
          </Pressable>
        ))}
      </View>
    </View>
  );
}

const useStyles = themed(() => ({
  all: { gap: 4 },
  presets: { flexDirection: 'row', flexWrap: 'wrap' },
  touch: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
  },
  dot: {
    width: 30,
    height: 30,
    alignItems: 'center',
    justifyContent: 'center',
    borderRadius: 15,
  },
}));
