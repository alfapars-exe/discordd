import { useCallback, useEffect, useRef, useState } from 'react';
import { Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  createEmailCampaignDraft,
  getEmailCampaignPreview,
  publishEmailCampaign,
} from '../../../client/src/api/emailCampaigns';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import { useAuthStore } from '../../../client/src/stores/authStore';
import type {
  CreateEmailCampaignRequest,
  EmailCampaignCategory,
  EmailCampaignPreview,
} from '../../../client/src/types/emailCampaign';
import { SERVER_URL } from '../../../client/src/utils/constants';
import { formatDateTime } from '../../../client/src/utils/dateFormat';
import { DateField } from '../inbox/DateField';
import { Button, Field, Heading } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { radius, space, themed } from '../ui/theme';
import { Facts } from './Facts';

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
const CATEGORIES: Record<EmailCampaignCategory, string> = {
  announcements: 'emailCampaignAnnouncements',
  tips: 'emailCampaignTips',
  recommendations: 'emailCampaignRecommendations',
};

type Draft = {
  category: EmailCampaignCategory;
  subject: string;
  body: string;
  /** ISO, or nothing while the date is not a date. */
  expires?: string;
  /** Once the server has it, its text can no longer change. */
  id?: string;
};
const emptyDraft = (): Draft => ({
  category: 'announcements',
  subject: '',
  body: '',
  expires: new Date(Date.now() + 7 * DAY).toISOString(),
});
const readDraft = (key: string): Draft => {
  const saved = sessionStorage.getItem(key);
  return saved ? JSON.parse(saved) : emptyDraft();
};

/** The server's own limits, so that a mistake is said before it is sent. */
function request({ category, subject, body, expires }: Draft): CreateEmailCampaignRequest | null {
  const fits = (text: string, max: number) =>
    text && text.trim() === text && Array.from(text).length <= max;
  const left = expires ? Date.parse(expires) - Date.now() : 0;
  if (!fits(subject, 120) || !fits(body, 10_000) || left < HOUR || left > 30 * DAY) return null;
  return { category, subject, body, expires_at: expires! };
}

export function Campaigns() {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const confirm = useConfirm();
  const userId = useAuthStore((s) => s.user?.id);
  const key = `hichat:platform-email-campaign:${SERVER_URL}:${userId}`;
  const [draft, setDraft] = useState(() => readDraft(key));
  const [round, setRound] = useState(0);
  const [preview, setPreview] = useState<EmailCampaignPreview>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<'emailCampaignValidation' | 'emailCampaignFailure'>();
  const open = useRef(true);
  const running = useRef(false);
  const { id } = draft;
  const campaign = preview?.campaign;
  const published = campaign?.status === 'published';
  const written = !!(draft.subject || draft.body || id);

  useEffect(() => {
    if (written && !published) sessionStorage.setItem(key, JSON.stringify(draft));
    else sessionStorage.removeItem(key);
  }, [key, draft, written, published]);

  /** One request at a time; what comes after the page is closed does not count. */
  const alone = useCallback(async (work: () => Promise<boolean>) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    setError(undefined);
    const worked = await work().catch(() => false);
    running.current = false;
    if (!open.current) return;
    setBusy(false);
    if (!worked) setError('emailCampaignFailure');
  }, []);
  const current = { isCurrent: () => open.current };
  const show = async (wanted: string) => {
    const answer = await getEmailCampaignPreview(wanted, current);
    if (!answer.data?.campaign) return undefined;
    setPreview(answer.data);
    return answer.data.campaign;
  };

  useEffect(() => {
    open.current = true;
    if (id) void alone(async () => !!(await show(id)));
    return () => {
      open.current = false;
    };
    // Only a draft left from before is asked for on opening.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const create = () => {
    const wanted = request(draft);
    if (!wanted) return setError('emailCampaignValidation');
    void alone(async () => {
      const { data } = await createEmailCampaignDraft(wanted, current);
      if (!data?.id) return false;
      setDraft((now) => ({ ...now, id: data.id }));
      return !!(await show(data.id));
    });
  };
  const publish = async () => {
    const sure = await confirm({
      title: t('emailCampaignPublish'),
      message: t('emailCampaignPublishConfirm', { count: preview!.eligible_recipients }),
      confirmLabel: t('emailCampaignPublish'),
      danger: true,
    });
    if (!sure || !useAuthStore.getState().user?.is_platform_admin) return;
    void alone(async () => {
      const { data } = await publishEmailCampaign(id!, current);
      if (data?.status === 'published') {
        setPreview(
          (now) => now && { ...now, campaign: data, eligible_recipients: data.recipient_count },
        );
        return true;
      }
      // It may have gone through without an answer; the same campaign tells.
      return (await show(id!))?.status === 'published';
    });
  };
  const reset = async () => {
    const sure =
      published ||
      (await confirm({
        title: t('emailCampaignReset'),
        message: t('emailCampaignUnsaved'),
        confirmLabel: t('emailCampaignReset'),
        danger: true,
      }));
    if (!sure || running.current) return;
    setDraft(emptyDraft());
    setPreview(undefined);
    setError(undefined);
    setRound((now) => now + 1);
  };
  const write = (change: Partial<Draft>) => setDraft((now) => ({ ...now, ...change }));

  return (
    <Page>
      <View style={styles.form}>
        <Text style={styles.note}>{t('emailCampaignDescription')}</Text>
        <Text style={styles.note}>{t('emailCampaignProviderNotice')}</Text>
      </View>
      {!id && (
        <>
          <SelectRow
            title={t('emailCampaignCategory')}
            value={draft.category}
            choices={Object.entries(CATEGORIES).map(([value, title]) => ({
              value: value as EmailCampaignCategory,
              title: t(title),
            }))}
            onChange={(category) => write({ category })}
            testID="campaign-category"
          />
          <View style={styles.form}>
            <Field
              label={t('emailCampaignSubject')}
              value={draft.subject}
              onChangeText={(subject) => write({ subject })}
              testID="campaign-subject"
            />
            <Field
              label={t('emailCampaignBody')}
              multiline
              value={draft.body}
              onChangeText={(body) => write({ body })}
              testID="campaign-body"
            />
            <DateField
              key={round}
              label={t('emailCampaignExpiry')}
              start={draft.expires ? new Date(draft.expires) : null}
              onChange={(date) => write({ expires: date?.toISOString() })}
              testID="campaign-expiry"
            />
          </View>
        </>
      )}
      {id && (
        <>
          <Heading>{t('emailCampaignPreview')}</Heading>
          {campaign ? (
            <>
              <Facts
                facts={[
                  [t('emailCampaignId'), id],
                  [t('emailCampaignCategory'), t(CATEGORIES[campaign.category])],
                  [t('emailCampaignSubject'), campaign.subject],
                  [t('emailCampaignExpiry'), formatDateTime(campaign.expires_at)],
                ]}
              />
              <Text selectable style={styles.body}>
                {campaign.body}
              </Text>
              <View style={styles.form}>
                <Text style={styles.strong}>
                  {t('emailCampaignEligible', { count: preview.eligible_recipients })}
                </Text>
                <Text style={styles.strong}>
                  {t(published ? 'emailCampaignPublished' : 'emailCampaignDraft')}
                </Text>
              </View>
            </>
          ) : (
            busy && (
              <View style={styles.form}>
                <Text style={styles.note}>{t('emailCampaignLoading')}</Text>
              </View>
            )
          )}
        </>
      )}
      <View style={styles.form}>
        {error && (
          <Text accessibilityRole="alert" style={styles.error}>
            {t(error)}
          </Text>
        )}
        {!id && (
          <Button
            title={t('emailCampaignCreate')}
            busy={busy}
            onPress={create}
            testID="campaign-create"
          />
        )}
        {id && !published && (
          <Button
            title={t('emailCampaignPreview')}
            kind="plain"
            busy={busy}
            onPress={() => void alone(async () => !!(await show(id)))}
            testID="campaign-preview"
          />
        )}
        {campaign?.status === 'draft' && (
          <Button
            title={t('emailCampaignPublish')}
            kind="danger"
            busy={busy}
            onPress={() => void publish()}
            testID="campaign-publish"
          />
        )}
        {written && (
          <Button
            title={t('emailCampaignReset')}
            kind="plain"
            disabled={busy}
            onPress={() => void reset()}
            testID="campaign-reset"
          />
        )}
      </View>
    </Page>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  note: { color: theme.muted },
  strong: { color: theme.title, fontSize: 16 },
  error: { color: theme.danger },
  body: {
    marginHorizontal: space[4],
    padding: space[3],
    borderRadius: radius.panel,
    backgroundColor: theme.field,
    color: theme.title,
    fontSize: 16,
  },
}));
