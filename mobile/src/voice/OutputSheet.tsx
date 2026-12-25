import { useEffect, useState } from 'react';
import { ActivityIndicator } from 'react-native';
import { useTranslation } from 'react-i18next';
import { useToastStore } from '../../../client/src/stores/toastStore';
import { Row } from '../ui/controls';
import { Sheet } from '../ui/Sheet';
import { audioOutputs, chooseOutput } from './audioOutput';

/** Earpiece, speaker or headphones, for the call that is running. */
export function OutputSheet({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { t } = useTranslation();
  const [outputs, setOutputs] = useState<{ id: string; title: string }[]>();
  useEffect(() => {
    if (!open) return undefined;
    let current = true;
    const show = (found: { id: string; title: string }[]) => {
      if (current) setOutputs(found);
    };
    audioOutputs().then(show, () => show([]));
    return () => {
      current = false;
    };
  }, [open]);
  const choose = (id: string) => {
    onClose();
    chooseOutput(id).catch(() =>
      useToastStore.getState().addToast('error', t('phone:voice.outputFailed')),
    );
  };
  return (
    <Sheet open={open} onClose={onClose} title={t('phone:voice.output')}>
      {!outputs && <ActivityIndicator />}
      {outputs?.length === 0 && <Row title={t('phone:voice.outputNone')} />}
      {outputs?.map(({ id, title }) => (
        <Row
          key={id}
          title={title}
          icon={id === 'speaker' || id === 'force_speaker' ? 'speaker' : 'headphones'}
          onPress={() => choose(id)}
          testID={`output-${id}`}
        />
      ))}
    </Sheet>
  );
}
