import { useState } from 'react';
import { Pressable, Text, View, type GestureResponderEvent } from 'react-native';
import { Row } from './controls';
import { Icon, type IconName } from './Icon';
import { Sheet } from './Sheet';
import { radius, space, target, themed, useTheme } from './theme';

export type Choice<T> = { value: T; title: string; detail?: string; icon?: IconName };

type Choices<T> = {
  title: string;
  value: T;
  choices: readonly Choice<T>[];
  onChange: (value: T) => void;
  disabled?: boolean;
  testID?: string;
};

/** A row that shows the chosen one of a few and lets another be chosen. */
export function SelectRow<T extends string | number | boolean | null>({
  title,
  value,
  choices,
  onChange,
  disabled,
  testID,
}: Choices<T>) {
  const theme = useTheme();
  const [open, setOpen] = useState(false);
  return (
    <>
      <Row
        title={title}
        detail={choices.find((choice) => choice.value === value)?.title}
        disabled={disabled}
        end={<Icon name="forward" />}
        onPress={() => setOpen(true)}
        testID={testID}
      />
      <Sheet open={open} onClose={() => setOpen(false)} title={title}>
        {choices.map((choice) => (
          <Row
            key={String(choice.value)}
            icon={choice.icon}
            title={choice.title}
            detail={choice.detail}
            selected={choice.value === value}
            end={choice.value === value && <Icon name="check" color={theme.primary} />}
            onPress={() => {
              setOpen(false);
              onChange(choice.value);
            }}
            testID={testID && `${testID}-${choice.value}`}
          />
        ))}
      </Sheet>
    </>
  );
}

/** Two to four views of one page, side by side. */
export function Segments<T extends string>({
  value,
  choices,
  onChange,
  testID,
}: Omit<Choices<T>, 'title' | 'disabled'>) {
  const styles = useStyles();
  return (
    <View accessibilityRole="tablist" style={styles.segments}>
      {choices.map((choice) => {
        const selected = choice.value === value;
        return (
          <Pressable
            key={choice.value}
            accessibilityRole="tab"
            accessibilityState={{ selected }}
            onPress={() => onChange(choice.value)}
            style={[styles.segment, selected && styles.chosen]}
            testID={testID && `${testID}-${choice.value}`}
          >
            <Text numberOfLines={1} style={selected ? styles.chosenText : styles.segmentText}>
              {choice.title}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}

type SliderProps = {
  title: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  /** While the finger moves. */
  onChange?: (value: number) => void;
  /** When it lets go, or a screen reader changes it. */
  onDone: (value: number) => void;
  /** The value in words, such as "80%". */
  show?: (value: number) => string;
  disabled?: boolean;
  testID?: string;
};

export function Slider({
  title,
  value,
  min,
  max,
  step = 1,
  onChange,
  onDone,
  show = String,
  disabled,
  testID,
}: SliderProps) {
  const styles = useStyles();
  const [width, setWidth] = useState(0);
  const [moving, setMoving] = useState<number>();
  const now = moving ?? value;
  const part = Math.min(1, Math.max(0, (now - min) / (max - min)));

  const fit = (wanted: number) => {
    const steps = Math.round((wanted - min) / step) * step + min;
    return Number(Math.min(max, Math.max(min, steps)).toFixed(4));
  };
  const at = (event: GestureResponderEvent) =>
    fit(min + (event.nativeEvent.locationX / Math.max(1, width)) * (max - min));
  const move = (next: number) => {
    setMoving(next);
    if (next !== now) onChange?.(next);
  };

  return (
    <View style={[styles.slider, disabled && styles.off]}>
      <View style={styles.sliderText}>
        <Text style={styles.sliderTitle}>{title}</Text>
        <Text style={styles.segmentText}>{show(now)}</Text>
      </View>
      <View
        accessible
        accessibilityRole="adjustable"
        accessibilityLabel={title}
        accessibilityState={{ disabled: !!disabled }}
        accessibilityValue={{ min, max, now, text: show(now) }}
        accessibilityActions={[{ name: 'increment' }, { name: 'decrement' }]}
        onAccessibilityAction={({ nativeEvent }) => {
          const next = fit(value + (nativeEvent.actionName === 'increment' ? step : -step));
          if (!disabled && next !== value) onDone(next);
        }}
        onLayout={(event) => setWidth(event.nativeEvent.layout.width)}
        onStartShouldSetResponder={() => !disabled}
        onResponderTerminationRequest={() => false}
        onResponderGrant={(event) => move(at(event))}
        onResponderMove={(event) => move(at(event))}
        onResponderRelease={() => {
          setMoving(undefined);
          if (now !== value || onChange) onDone(now);
        }}
        onResponderTerminate={() => setMoving(undefined)}
        style={styles.touch}
        testID={testID}
      >
        {/* Touches are measured against the whole control, never its parts. */}
        <View pointerEvents="none" style={styles.track}>
          <View style={[styles.filled, { width: `${part * 100}%` }]} />
        </View>
        <View pointerEvents="none" style={[styles.thumb, { left: part * width - 11 }]} />
      </View>
    </View>
  );
}

const useStyles = themed((theme) => ({
  segments: {
    flexDirection: 'row',
    margin: space[4],
    padding: space[1],
    borderRadius: radius.control,
    backgroundColor: theme.field,
  },
  segment: {
    flex: 1,
    minHeight: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: space[2],
    borderRadius: radius.control,
  },
  chosen: { backgroundColor: theme.selected },
  chosenText: { color: theme.title, fontWeight: '700' },
  segmentText: { color: theme.muted },
  slider: { paddingHorizontal: space[4], paddingTop: space[2] },
  off: { opacity: 0.5 },
  sliderText: { flexDirection: 'row', justifyContent: 'space-between' },
  sliderTitle: { color: theme.title, fontSize: 16 },
  touch: { height: target.touch, justifyContent: 'center' },
  track: { height: 4, borderRadius: 2, backgroundColor: theme.selected },
  filled: { height: 4, borderRadius: 2, backgroundColor: theme.primary },
  thumb: {
    position: 'absolute',
    width: 22,
    height: 22,
    borderRadius: 11,
    backgroundColor: theme.primary,
  },
}));
