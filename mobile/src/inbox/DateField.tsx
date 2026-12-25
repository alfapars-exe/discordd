import { useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Field } from '../ui/controls';
import { space, themed } from '../ui/theme';

const two = (value: number) => String(value).padStart(2, '0');
const dateText = (date: Date) =>
  `${two(date.getDate())}.${two(date.getMonth() + 1)}.${date.getFullYear()}`;
const timeText = (date: Date) => `${two(date.getHours())}:${two(date.getMinutes())}`;

/** Puts the dots and colons in while digits are typed. */
const masked = (text: string, mark: string, lengths: number[]) => {
  let digits = text.replace(/\D/g, '');
  const parts: string[] = [];
  for (const length of lengths) {
    if (!digits) break;
    parts.push(digits.slice(0, length));
    digits = digits.slice(length);
  }
  return parts.join(mark);
};

/** The moment written, or null when there is no such date. */
export function readDate(date: string, time: string): Date | null {
  const day = /^(\d\d)\.(\d\d)\.(\d{4})$/.exec(date);
  const clock = /^(\d\d):(\d\d)$/.exec(time);
  if (!day || !clock) return null;
  const read = new Date(+day[3]!, +day[2]! - 1, +day[1]!, +clock[1]!, +clock[2]!);
  return dateText(read) === date && timeText(read) === time ? read : null;
}

type Props = {
  label: string;
  /** Read once; give the field another `key` to set it anew. */
  start: Date | null;
  /** Null while nothing is written or it is no date. */
  onChange: (value: Date | null) => void;
  testID: string;
};

/** A day and a time, typed as numbers in the phone's time zone. */
export function DateField({ label, start, onChange, testID }: Props) {
  const styles = useStyles();
  const { t } = useTranslation('phone');
  const [date, setDate] = useState(start ? dateText(start) : '');
  const [time, setTime] = useState(start ? timeText(start) : '');
  const wrong = date.length === 10 && time.length === 5 && !readDate(date, time);
  return (
    <View style={styles.box}>
      <Text style={styles.label}>{label}</Text>
      <View style={styles.fields}>
        <View style={styles.date}>
          <Field
            label={t('inbox.date')}
            placeholder={t('inbox.dateHint')}
            keyboardType="number-pad"
            maxLength={10}
            value={date}
            onChangeText={(text) => {
              const next = masked(text, '.', [2, 2, 4]);
              setDate(next);
              onChange(readDate(next, time));
            }}
            testID={`${testID}-date`}
          />
        </View>
        <View style={styles.time}>
          <Field
            label={t('inbox.time')}
            placeholder={t('inbox.timeHint')}
            keyboardType="number-pad"
            maxLength={5}
            value={time}
            onChangeText={(text) => {
              const next = masked(text, ':', [2, 2]);
              setTime(next);
              onChange(readDate(date, next));
            }}
            testID={`${testID}-time`}
          />
        </View>
      </View>
      {wrong && (
        <Text accessibilityRole="alert" style={styles.wrong}>
          {t('inbox.dateWrong')}
        </Text>
      )}
    </View>
  );
}

const useStyles = themed((theme) => ({
  box: { gap: space[1] },
  label: { color: theme.title, fontSize: 16 },
  fields: { flexDirection: 'row', gap: space[2] },
  date: { flex: 3 },
  time: { flex: 2 },
  wrong: { color: theme.danger },
}));
