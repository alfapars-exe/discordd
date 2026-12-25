import { useCallback, useState } from 'react';
import { FlatList, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  adminGetFeedbackTicket,
  adminListFeedbackTickets,
  adminReplyToFeedback,
  adminUpdateFeedbackStatus,
  createFeedbackTicket,
} from '../../../client/src/api/feedback';
import type { FeedbackReply } from '../../../client/src/types';
import { formatDate, formatDateTime } from '../../../client/src/utils/dateFormat';
import { ListState } from '../inbox/ListState';
import { PictureField } from '../inbox/PictureField';
import { Button, Field, Heading, Row } from '../ui/controls';
import { Icon } from '../ui/Icon';
import { SelectRow } from '../ui/inputs';
import { Page } from '../ui/Screen';
import { space, themed } from '../ui/theme';
import { Facts } from './Facts';
import { Files } from './Files';
import { Leave } from './Leave';
import { PAGE_SIZE, Pager } from './Pager';
import type { AdminProps } from './sections';
import { useChange, useFreshLoad, useOpenAdmin } from './useAdmin';

const NEW = 'new';
const STATUSES = ['open', 'in_progress', 'resolved', 'closed'];
const TYPES = ['bug', 'suggestion', 'question', 'other'];

export function Feedback({ id }: AdminProps) {
  if (id === NEW) return <NewTicket />;
  return id ? <Ticket id={id} /> : <Tickets />;
}

function Tickets() {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const open = useOpenAdmin();
  const [status, setStatus] = useState('');
  const [type, setType] = useState('');
  const [page, setPage] = useState(0);
  const load = useCallback(
    () => adminListFeedbackTickets({ status, type, limit: PAGE_SIZE, offset: page * PAGE_SIZE }),
    [status, type, page],
  );
  const { data, loading, failed, reload } = useFreshLoad(load);
  const tickets = data?.tickets ?? [];

  return (
    <FlatList
      data={failed ? [] : tickets}
      keyExtractor={(ticket) => ticket.id}
      onRefresh={() => void reload()}
      refreshing={loading && tickets.length > 0}
      ListHeaderComponent={
        <>
          <View style={styles.form}>
            <Button
              title={t('feedbackNewTicket')}
              onPress={() => open('platform-feedback', NEW)}
              testID="feedback-new"
            />
          </View>
          <SelectRow
            title={t('platformReportStatus')}
            value={status}
            choices={[
              { value: '', title: t('adminFeedbackAllStatuses') },
              ...STATUSES.map((value) => ({ value, title: t(`feedbackStatus_${value}`) })),
            ]}
            onChange={(next) => {
              setStatus(next);
              setPage(0);
            }}
            testID="feedback-filter-status"
          />
          <SelectRow
            title={t('feedbackTypeLabel')}
            value={type}
            choices={[
              { value: '', title: t('adminFeedbackAllTypes') },
              ...TYPES.map((value) => ({ value, title: t(`feedbackType_${value}`) })),
            ]}
            onChange={(next) => {
              setType(next);
              setPage(0);
            }}
            testID="feedback-filter-type"
          />
        </>
      }
      ListEmptyComponent={
        <ListState
          loading={loading}
          error={failed && t('feedbackLoadError')}
          empty={t('adminFeedbackEmpty')}
          onRetry={() => void reload()}
        />
      }
      ListFooterComponent={<Pager page={page} total={data?.total ?? 0} onChange={setPage} />}
      renderItem={({ item }) => (
        <Row
          title={item.subject}
          detail={[
            item.display_name || item.username,
            t(`feedbackType_${item.type}`),
            t(`feedbackStatus_${item.status}`),
            item.reply_count ? `${item.reply_count} ${t('feedbackReplies')}` : '',
            formatDate(item.created_at),
          ]
            .filter(Boolean)
            .join(' · ')}
          end={<Icon name="forward" />}
          onPress={() => open('platform-feedback', item.id)}
          testID={`feedback-${item.id}`}
        />
      )}
    />
  );
}

function Ticket({ id }: { id: string }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const load = useCallback(() => adminGetFeedbackTicket(id), [id]);
  const { data, loading, failed, reload } = useFreshLoad(load);
  const { busy, run } = useChange();
  const [text, setText] = useState('');
  const [files, setFiles] = useState<File[]>([]);

  if (!data) {
    return (
      <ListState
        loading={loading}
        error={failed && t('feedbackLoadError')}
        empty={t('phone:admin.gone')}
        onRetry={() => void reload()}
      />
    );
  }
  const { ticket, replies } = data;
  const changeStatus = async (status: string) => {
    const done = await run(() => adminUpdateFeedbackStatus(id, status), {
      done: t('adminFeedbackStatusUpdated'),
      failed: 'settings:adminFeedbackStatusError',
    });
    if (done) void reload();
  };
  const reply = async () => {
    const done = await run(
      () => adminReplyToFeedback(id, text.trim(), files.length ? files : undefined),
      { failed: 'settings:feedbackReplyError' },
    );
    if (!done) return;
    setText('');
    setFiles([]);
    void reload();
  };

  return (
    <Page>
      <Facts
        facts={[
          [t('feedbackSubjectLabel'), ticket.subject],
          [t('feedbackTypeLabel'), t(`feedbackType_${ticket.type}`)],
          [
            t('phone:admin.sender'),
            `${ticket.display_name || ticket.username} · ${formatDateTime(ticket.created_at)}`,
          ],
          [t('feedbackContentLabel'), ticket.content],
        ]}
      />
      <Files files={ticket.attachments ?? []} />
      <SelectRow
        title={t('platformReportStatus')}
        value={ticket.status as string}
        choices={STATUSES.map((value) => ({ value, title: t(`feedbackStatus_${value}`) }))}
        disabled={busy}
        onChange={(status) => void changeStatus(status)}
        testID="feedback-status"
      />
      {replies?.map((one) => (
        <Reply key={one.id} reply={one} />
      ))}
      <Heading>{t('feedbackSendReply')}</Heading>
      <View style={styles.form}>
        <Field
          label={t('feedbackReplyPlaceholder')}
          multiline
          maxLength={5000}
          value={text}
          onChangeText={setText}
          testID="feedback-reply"
        />
        <PictureField files={files} onChange={setFiles} testID="feedback-pictures" />
        <Button
          title={t('feedbackSendReply')}
          busy={busy}
          disabled={!text.trim()}
          onPress={() => void reply()}
          testID="feedback-reply-send"
        />
      </View>
    </Page>
  );
}

function Reply({ reply }: { reply: FeedbackReply }) {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const about = [
    reply.display_name || reply.username,
    reply.is_admin && t('feedbackAdminBadge'),
    formatDateTime(reply.created_at),
  ];
  return (
    <>
      <View style={styles.reply}>
        <Text style={styles.about}>{about.filter(Boolean).join(' · ')}</Text>
        <Text selectable style={styles.text}>
          {reply.content}
        </Text>
      </View>
      <Files files={reply.attachments ?? []} />
    </>
  );
}

function NewTicket() {
  const styles = useStyles();
  const { t } = useTranslation('settings');
  const { busy, run } = useChange();
  const [type, setType] = useState('bug');
  const [subject, setSubject] = useState('');
  const [content, setContent] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const [sent, setSent] = useState(false);

  const send = async () => {
    const done = await run(
      () =>
        createFeedbackTicket({
          type,
          subject: subject.trim(),
          content: content.trim(),
          files: files.length ? files : undefined,
        }),
      { done: t('feedbackSubmitSuccess'), failed: 'settings:feedbackSubmitError' },
    );
    if (done) setSent(true);
  };
  if (sent) return <Leave />;

  return (
    <Page>
      <SelectRow
        title={t('feedbackTypeLabel')}
        value={type}
        choices={TYPES.map((value) => ({ value, title: t(`feedbackType_${value}`) }))}
        onChange={setType}
        testID="feedback-type"
      />
      <View style={styles.form}>
        <Field
          label={t('feedbackSubjectLabel')}
          placeholder={t('feedbackSubjectPlaceholder')}
          maxLength={200}
          value={subject}
          onChangeText={setSubject}
          testID="feedback-subject"
        />
        <Field
          label={t('feedbackContentLabel')}
          placeholder={t('feedbackContentPlaceholder')}
          multiline
          maxLength={5000}
          value={content}
          onChangeText={setContent}
          testID="feedback-content"
        />
        <PictureField files={files} onChange={setFiles} testID="feedback-pictures" />
        <Button
          title={t('feedbackSubmit')}
          busy={busy}
          disabled={!subject.trim() || content.trim().length < 10}
          onPress={() => void send()}
          testID="feedback-send"
        />
      </View>
    </Page>
  );
}

const useStyles = themed((theme) => ({
  form: { padding: space[4], gap: space[3] },
  reply: {
    marginHorizontal: space[4],
    marginVertical: space[1],
    padding: space[3],
    backgroundColor: theme.raised,
    gap: space[1],
  },
  about: { color: theme.muted, fontSize: 13 },
  text: { color: theme.title, fontSize: 16 },
}));
