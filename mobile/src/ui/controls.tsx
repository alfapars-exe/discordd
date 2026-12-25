import type { ReactNode } from 'react';
import {
  ActivityIndicator,
  Pressable,
  Switch,
  Text,
  TextInput,
  View,
  type TextInputProps,
} from 'react-native';
import { useAccessibilityStore } from '../../../client/src/stores/accessibilityStore';
import { Icon, type IconName } from './Icon';
import { radius, space, target, themed, useTheme } from './theme';

type ButtonProps = {
  title: string;
  onPress: () => void;
  kind?: 'primary' | 'plain' | 'danger';
  busy?: boolean;
  disabled?: boolean;
  testID?: string;
};

export function Button({ title, onPress, kind = 'primary', busy, disabled, testID }: ButtonProps) {
  const styles = useStyles();
  const theme = useTheme();
  const off = disabled || busy;
  const color = kind === 'plain' ? theme.title : theme.onPrimary;
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityState={{ disabled: !!off, busy: !!busy }}
      disabled={off}
      onPress={onPress}
      style={[styles.button, styles[kind], off && styles.off]}
      testID={testID}
    >
      {busy ? (
        <ActivityIndicator color={color} />
      ) : (
        <Text style={[styles.buttonText, { color }]}>{title}</Text>
      )}
    </Pressable>
  );
}

type IconButtonProps = {
  icon: IconName;
  /** Read out by screen readers. */
  label: string;
  onPress: () => void;
  color?: string;
  disabled?: boolean;
  selected?: boolean;
  testID?: string;
};

export function IconButton({
  icon,
  label,
  onPress,
  color,
  disabled,
  selected,
  testID,
}: IconButtonProps) {
  const styles = useStyles();
  const theme = useTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityState={{ disabled: !!disabled, selected: !!selected }}
      disabled={disabled}
      onPress={onPress}
      style={[styles.iconButton, disabled && styles.off]}
      testID={testID}
    >
      <Icon name={icon} color={color ?? (selected ? theme.primary : theme.text)} />
    </Pressable>
  );
}

export function Field({
  label,
  error,
  style,
  ...input
}: TextInputProps & { label: string; error?: string | null }) {
  const styles = useStyles();
  const theme = useTheme();
  return (
    <View style={styles.field}>
      <Text style={styles.label}>{label}</Text>
      <TextInput
        accessibilityLabel={label}
        placeholderTextColor={theme.muted}
        style={[styles.input, style]}
        {...input}
      />
      {!!error && (
        <Text accessibilityRole="alert" style={styles.error}>
          {error}
        </Text>
      )}
    </View>
  );
}

type RowProps = {
  title: string;
  detail?: string;
  icon?: IconName;
  /** In place of the icon, such as an avatar. */
  start?: ReactNode;
  end?: ReactNode;
  danger?: boolean;
  disabled?: boolean;
  /** The chosen one of a list of choices. */
  selected?: boolean;
  onPress?: () => void;
  onLongPress?: () => void;
  testID?: string;
};

/** One line of a list or a menu. */
export function Row({
  title,
  detail,
  icon,
  start,
  end,
  danger,
  disabled,
  selected,
  ...rest
}: RowProps) {
  const styles = useStyles();
  const theme = useTheme();
  const pressable = !!rest.onPress || !!rest.onLongPress;
  return (
    <Pressable
      accessible={pressable || undefined}
      accessibilityRole={pressable ? 'button' : undefined}
      accessibilityLabel={pressable ? [title, detail].filter(Boolean).join(', ') : undefined}
      accessibilityState={{ disabled: !!disabled, selected }}
      disabled={disabled || !pressable}
      style={({ pressed }) => [styles.row, pressed && styles.pressed, disabled && styles.off]}
      {...rest}
    >
      {start ?? (icon && <Icon name={icon} color={danger ? theme.danger : theme.muted} />)}
      <View style={styles.grow}>
        <Text numberOfLines={1} style={[styles.rowTitle, danger && styles.dangerText]}>
          {title}
        </Text>
        {!!detail && (
          <Text numberOfLines={2} style={styles.detail}>
            {detail}
          </Text>
        )}
      </View>
      {end}
    </Pressable>
  );
}

type SwitchRowProps = {
  title: string;
  detail?: string;
  value: boolean;
  onChange: (value: boolean) => void;
  disabled?: boolean;
  testID?: string;
};

export function SwitchRow({ title, detail, value, onChange, disabled, testID }: SwitchRowProps) {
  const styles = useStyles();
  const theme = useTheme();
  const signs = useAccessibilityStore((s) => s.showSwitchIndicators);
  return (
    <View style={styles.row}>
      <View style={styles.grow}>
        <Text style={styles.rowTitle}>{title}</Text>
        {!!detail && <Text style={styles.detail}>{detail}</Text>}
      </View>
      {signs && (
        <Text accessibilityElementsHidden importantForAccessibility="no" style={styles.rowTitle}>
          {value ? '✓' : '✕'}
        </Text>
      )}
      <Switch
        accessibilityLabel={title}
        disabled={disabled}
        onValueChange={onChange}
        thumbColor={theme.onPrimary}
        trackColor={{ true: theme.primary, false: theme.selected }}
        value={value}
        testID={testID}
      />
    </View>
  );
}

/** The heading of a group of rows. */
export function Heading({ children }: { children: string }) {
  const styles = useStyles();
  return (
    <Text accessibilityRole="header" style={styles.heading}>
      {children}
    </Text>
  );
}

export function Badge({ count }: { count: number }) {
  const styles = useStyles();
  if (count <= 0) return null;
  return <Text style={styles.badge}>{count > 99 ? '99+' : count}</Text>;
}

const useStyles = themed((theme) => ({
  button: {
    minHeight: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
    paddingHorizontal: space[4],
    borderRadius: radius.control,
  },
  primary: { backgroundColor: theme.primary },
  plain: { backgroundColor: theme.selected },
  danger: { backgroundColor: theme.danger },
  off: { opacity: 0.5 },
  buttonText: { fontSize: 16, fontWeight: '700' },
  iconButton: {
    width: target.touch,
    height: target.touch,
    alignItems: 'center',
    justifyContent: 'center',
  },
  field: { gap: space[1] },
  label: { color: theme.muted, fontSize: 13, fontWeight: '700' },
  input: {
    minHeight: target.touch,
    paddingHorizontal: space[3],
    borderRadius: radius.field,
    backgroundColor: theme.field,
    color: theme.title,
    fontSize: 16,
  },
  error: { color: theme.danger },
  row: {
    minHeight: theme.row(),
    flexDirection: 'row',
    alignItems: 'center',
    gap: space[3],
    paddingHorizontal: space[4],
    paddingVertical: space[2],
  },
  pressed: { backgroundColor: theme.field },
  grow: { flex: 1 },
  rowTitle: { color: theme.title, fontSize: 16 },
  dangerText: { color: theme.danger },
  detail: { color: theme.muted, fontSize: 13 },
  heading: {
    paddingHorizontal: space[4],
    paddingTop: space[5],
    paddingBottom: space[1],
    color: theme.muted,
    fontSize: 13,
    fontWeight: '700',
  },
  badge: {
    overflow: 'hidden',
    minWidth: 20,
    paddingHorizontal: 6,
    borderRadius: 10,
    backgroundColor: theme.danger,
    color: '#ffffff',
    fontSize: 12,
    fontWeight: '700',
    lineHeight: 20,
    textAlign: 'center',
  },
}));
