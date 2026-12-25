import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import { Sheet } from '../../ui/Sheet';
import { space, themed } from '../../ui/theme';

export type LegalText = 'terms' | 'privacy';

/** Title and paragraphs of each part, by their keys. */
const parts: Record<LegalText, string[][]> = {
  terms: [
    ...['acceptance', 'service', 'account', 'content'].map((name) => [
      `${name}Title`,
      `${name}Desc`,
    ]),
    ['conductTitle', 'conductDesc', ...[1, 2, 3, 4, 5].map((n) => `conductItem${n}`)],
    ...[
      'ip',
      'disclaimer',
      'liability',
      'indemnity',
      'termination',
      'copyright',
      'selfHost',
      'voice',
      'changes',
      'law',
      'contact',
    ].map((name) => [`${name}Title`, `${name}Desc`]),
  ],
  privacy: [
    ['introTitle', 'introDesc'],
    ['dataCollectedTitle', 'dataItem1', 'dataItem2', 'dataItem3', 'dataItem4'],
    ['dataUsageTitle', 'dataUsageDesc', 'usageItem1', 'usageItem2', 'usageItem3'],
    ...['noTracking', 'dataSharing', 'selfHost', 'deletion', 'contact'].map((name) => [
      `${name}Title`,
      `${name}Desc`,
    ]),
  ],
};

export function Legal({ text, onClose }: { text?: LegalText; onClose: () => void }) {
  const styles = useStyles();
  const { t } = useTranslation(['terms', 'privacy']);
  return (
    <Sheet open={!!text} onClose={onClose} title={text && t(`${text}:title`)}>
      {text &&
        parts[text].map(([title, ...lines]) => (
          <View key={title} style={styles.part}>
            <Text accessibilityRole="header" style={styles.title}>
              {t(`${text}:${title}`)}
            </Text>
            {lines.map((line) => (
              <Text key={line} style={styles.text}>
                {t(`${text}:${line}`)}
              </Text>
            ))}
          </View>
        ))}
    </Sheet>
  );
}

const useStyles = themed((theme) => ({
  part: { paddingHorizontal: space[4], paddingBottom: space[4], gap: space[2] },
  title: { color: theme.title, fontSize: 16, fontWeight: '700' },
  text: { color: theme.text, lineHeight: 20 },
}));
