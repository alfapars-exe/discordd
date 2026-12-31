import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useChannelStore } from '../../../client/src/stores/channelStore';
import { useDMStore } from '../../../client/src/stores/dmStore';
import { useServerStore } from '../../../client/src/stores/serverStore';
import { useUIStore } from '../../../client/src/stores/uiStore';
import { ExactField, Note } from '../account/parts';
import { contains } from '../client/contains';
import { memberName } from '../people/names';
import { Row } from '../ui/controls';
import { Sheet } from '../ui/Sheet';

/** Typing more brings the others up. */
const shown = 50;

/** Finds a channel of the open server or a direct message by its name, and opens it. */
export function QuickSwitcher({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation('common');
  return (
    <Sheet open={open} onClose={onClose} title={t('quickSwitcher')}>
      <Results onClose={onClose} />
    </Sheet>
  );
}

function Results({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation('common');
  const [query, setQuery] = useState('');
  const categories = useChannelStore((s) => s.categories);
  const direct = useDMStore((s) => s.channels);
  const server = useServerStore((s) => s.servers.find((one) => one.id === s.activeServerId));

  const found = [
    ...categories.flatMap(({ category, channels }) =>
      channels.flatMap(({ id, name, type }) =>
        type === 'thread' ? [] : [{ id, name, type, detail: category.name }],
      ),
    ),
    ...direct.map(({ id, other_user: person }) => ({
      id,
      name: person ? memberName(person) : 'DM',
      type: 'dm' as const,
      detail: undefined,
    })),
  ].filter(({ name }) => contains(name, query));

  return (
    <>
      <ExactField
        label={t('quickSwitcherPlaceholder')}
        value={query}
        onChangeText={setQuery}
        returnKeyType="search"
        testID="quick-search"
      />
      {!found.length && <Note>{t('noResults')}</Note>}
      {found.slice(0, shown).map(({ id, name, type, detail }) => (
        <Row
          key={id}
          title={name}
          detail={detail}
          icon={type === 'dm' ? 'message' : type === 'voice' ? 'speaker' : 'hash'}
          onPress={() => {
            onClose();
            const info =
              type !== 'dm' && server
                ? { serverId: server.id, serverName: server.name, serverIconUrl: server.icon_url }
                : undefined;
            useUIStore.getState().openTab(id, type, name, info);
          }}
          testID={`found-${id}`}
        />
      ))}
    </>
  );
}
