import { useRef } from 'react';
import type { IconName } from './Icon';
import { Row } from './controls';
import { Sheet } from './Sheet';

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
  const chosen = useRef<() => void>(undefined);
  const act = () => {
    chosen.current?.();
    chosen.current = undefined;
  };
  return (
    <Sheet open={open} onClose={onClose} onClosed={act} title={title}>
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
                chosen.current = item.onPress;
                onClose();
              }}
            />
          ),
      )}
    </Sheet>
  );
}
