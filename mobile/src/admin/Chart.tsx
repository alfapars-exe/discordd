import { useState } from 'react';
import { Text, View } from 'react-native';
import Svg, { Path } from 'react-native-svg';
import { useTranslation } from 'react-i18next';
import { space, themed } from '../ui/theme';

export type Line = { name: string; color: string; values: number[] };

const HEIGHT = 120;

type Props = {
  title: string;
  lines: Line[];
  /** The first and the last moment, as people read them. */
  from: string;
  to: string;
  format: (value: number) => string;
};

/** Lines over time from zero up; the numbers are in the text below. */
export function Chart({ title, lines, from, to, format }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  const [width, setWidth] = useState(0);
  const top = Math.max(...lines.flatMap((line) => line.values)) || 1;
  const path = (values: number[]) =>
    values
      .map((value, index) => {
        const x = (index / Math.max(values.length - 1, 1)) * width;
        const y = HEIGHT - 2 - (value / top) * (HEIGHT - 4);
        return `${index ? 'L' : 'M'}${x.toFixed(1)} ${y.toFixed(1)}`;
      })
      .join(' ');

  return (
    <View style={styles.chart}>
      <Text style={styles.title}>{title}</Text>
      <View style={styles.area} onLayout={(e) => setWidth(e.nativeEvent.layout.width)}>
        {width > 0 && (
          <Svg width={width} height={HEIGHT} accessible={false}>
            {lines.map((line) => (
              <Path
                key={line.name}
                d={path(line.values)}
                stroke={line.color}
                strokeWidth={2}
                fill="none"
              />
            ))}
          </Svg>
        )}
      </View>
      <View style={styles.times}>
        <Text style={styles.text}>{from}</Text>
        <Text style={styles.text}>{to}</Text>
      </View>
      {lines.map(({ name, color, values }) => (
        <View key={name} style={styles.line}>
          <View style={[styles.dot, { backgroundColor: color }]} />
          <Text style={styles.text}>
            {[
              name,
              t('admin.latest', { value: format(values.at(-1) ?? 0) }),
              t('admin.highest', { value: format(Math.max(...values)) }),
            ].join(' · ')}
          </Text>
        </View>
      ))}
    </View>
  );
}

const useStyles = themed((theme) => ({
  chart: { padding: space[4], gap: space[1] },
  title: { color: theme.title, fontSize: 16 },
  area: { height: HEIGHT, backgroundColor: theme.field },
  times: { flexDirection: 'row', justifyContent: 'space-between' },
  line: { flexDirection: 'row', alignItems: 'center', gap: space[2] },
  dot: { width: 10, height: 10, borderRadius: 5 },
  text: { flexShrink: 1, color: theme.muted, fontSize: 13 },
}));
