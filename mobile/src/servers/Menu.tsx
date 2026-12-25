import { Platform } from 'react-native';
import type { IconName } from '../ui/Icon';
import { Row } from '../ui/controls';
import { Sheet } from '../ui/Sheet';

export type MenuItem = {
  title: string;
  icon?: IconName;
  detail?: string;
  danger?: boolean;
  disabled?: boolean;
  /** For actions that are repeated, or that show more items. */
  keepOpen?: boolean;
  onPress: () => void;
  testID: string;
};

/** Actions from the bottom. It closes first, so that a question or a toast is not hidden by it. */
export function Menu({
  title,
  items,
  open,
  onClose,
}: {
  title?: string;
  items: (MenuItem | false | undefined)[];
  open: boolean;
  onClose: () => void;
}) {
  return (
    <Sheet open={open} onClose={onClose} title={title}>
      {items.map(
        (item) =>
          item && (
            <Row
              key={item.testID}
              title={item.title}
              icon={item.icon}
              detail={item.detail}
              danger={item.danger}
              disabled={item.disabled}
              testID={item.testID}
              onPress={() => {
                if (item.keepOpen) return item.onPress();
                onClose();
                // iOS shows no second modal while the first is still sliding away.
                setTimeout(item.onPress, Platform.OS === 'ios' ? 400 : 0);
              }}
            />
          ),
      )}
    </Sheet>
  );
}
