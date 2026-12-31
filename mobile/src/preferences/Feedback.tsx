import { useEffect, useState } from 'react';
import { Image, Pressable, Text, View } from 'react-native';
import { useTranslation } from 'react-i18next';
import {
  addFeedbackReply,
  createFeedbackTicket,
  deleteFeedbackTicket,
  getFeedbackTicket,
  listMyFeedbackTickets,
} from '../../../client/src/api/feedback';
import { useConfirm } from '../../../client/src/hooks/useConfirm';
import type {
  FeedbackAttachment,
  FeedbackReply,
  FeedbackTicket,
  FeedbackType,
} from '../../../client/src/types';
import { formatDate, formatDateTime } from '../../../client/src/utils/dateFormat';
import { assetSource } from '../client/assets';
import { pickPictures } from '../client/pick';
import { Button, Field, Heading, IconButton, Row } from '../ui/controls';
import { SelectRow } from '../ui/inputs';
import { radius, space, themed } from '../ui/theme';
import { Form, Note } from './parts';
import { useRequests, useUnsaved } from './requests';

const maxPictures = 4;
const pictureTypes = ['image/jpeg', 'image/png', 'image/gif', 'image/webp'];
type Opened = { ticket: FeedbackTicket; replies: FeedbackReply[] };
type Requests = ReturnType<typeof useRequests>;

export function Feedback() {
  const { t } = useTranslation(['settings', 'common']);
  const requests = useRequests();
  const { busy, problem, notice, setNotice, isCurrent, run } = requests;
  const [tickets, setTickets] = useState<FeedbackTicket[]>();
  const [total, setTotal] = useState(0);
  const [shown, setShown] = useState<Opened | 'new'>();
  const [draft, setDraft] = useState(false);
  const back = () => {
    setShown(undefined);
    setDraft(false);
  };
  useUnsaved(draft, shown ? back : undefined);

  const load = async (offset = 0) => {
    const { data, error } = await listMyFeedbackTickets(20, offset);
    if (!isCurrent()) return;
    if (!data) throw new Error(error);
    const more = data.tickets ?? [];
    // A ticket sent meanwhile moves the rest, so one may come twice.
    setTickets((all = []) =>
      offset ? [...all, ...more.filter((m) => !all.some(({ id }) => id === m.id))] : more,
    );
    setTotal(data.total);
  };
  const refresh = (offset?: number) => run(t('feedbackLoadError'), () => load(offset));
  useEffect(() => {
    void refresh();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const open = (id: string) =>
    run(t('feedbackLoadError'), async () => {
      const { data, error } = await getFeedbackTicket(id);
      if (!isCurrent()) return;
      if (!data) throw new Error(error);
      setShown({ ticket: data.ticket, replies: data.replies ?? [] });
    });
  const done = async (text: string) => {
    back();
    setNotice(text);
    // What was asked for is done, even if the list cannot be loaded now.
    await load().catch(() => {});
  };

  return (
    <>
      {!!problem && (
        <Note problem testID="feedback-problem">
          {problem}
        </Note>
      )}
      {!!notice && <Note testID="feedback-notice">{notice}</Note>}
      {shown === 'new' ? (
        <NewTicket requests={requests} onDraft={setDraft} onDone={done} />
      ) : shown ? (
        <Ticket
          {...shown}
          requests={requests}
          onDraft={setDraft}
          onReply={(reply) => setShown({ ...shown, replies: [...shown.replies, reply] })}
          onDone={done}
        />
      ) : (
        <>
          <Form>
            <Button
              title={t('feedbackNewTicket')}
              onPress={() => setShown('new')}
              testID="feedback-new"
            />
          </Form>
          {!tickets && busy && <Note>{t('feedbackLoading')}</Note>}
          {!tickets && !busy && (
            <Form>
              <Button
                title={t('preferencesSync.retry')}
                kind="plain"
                onPress={() => void refresh()}
                testID="feedback-retry"
              />
            </Form>
          )}
          {tickets?.length === 0 && <Note testID="feedback-empty">{t('feedbackEmpty')}</Note>}
          {tickets?.map((ticket) => (
            <Row
              key={ticket.id}
              title={ticket.subject}
              detail={[
                t(`feedbackType_${ticket.type}`),
                t(`feedbackStatus_${ticket.status}`),
                ticket.reply_count ? `${ticket.reply_count} ${t('feedbackReplies')}` : '',
                formatDate(ticket.created_at),
              ]
                .filter(Boolean)
                .join(' · ')}
              disabled={busy}
              onPress={() => void open(ticket.id)}
              testID={`feedback-${ticket.id}`}
            />
          ))}
          {!!tickets && total > tickets.length && (
            <>
              <Note>{t('feedbackShowingOf', { shown: tickets.length, total })}</Note>
              <Form>
                <Button
                  title={t('common:showMore')}
                  kind="plain"
                  busy={busy}
                  onPress={() => void refresh(tickets.length)}
                  testID="feedback-more"
                />
              </Form>
            </>
          )}
        </>
      )}
    </>
  );
}

type PartProps = {
  requests: Requests;
  onDraft: (unsaved: boolean) => void;
  onDone: (notice: string) => Promise<void>;
};

function NewTicket({ requests, onDraft, onDone }: PartProps) {
  const { t } = useTranslation('settings');
  const { busy, isCurrent, run } = requests;
  const [type, setType] = useState<FeedbackType>('bug');
  const [subject, setSubject] = useState('');
  const [content, setContent] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const unsaved = !!subject || !!content || files.length > 0;
  useEffect(() => onDraft(unsaved), [onDraft, unsaved]);

  const send = () =>
    run(t('feedbackSubmitError'), async () => {
      const res = await createFeedbackTicket({
        type,
        subject: subject.trim(),
        content: content.trim(),
        files: files.length ? files : undefined,
      });
      if (!isCurrent()) return;
      if (!res.success) throw new Error(res.error);
      await onDone(t('feedbackSubmitSuccess'));
    });

  return (
    <>
      <Heading>{t('feedbackNewTicket')}</Heading>
      <SelectRow
        title={t('feedbackTypeLabel')}
        value={type}
        choices={(['bug', 'suggestion', 'question', 'other'] as const).map((value) => ({
          value,
          title: t(`feedbackType_${value}`),
        }))}
        disabled={busy}
        onChange={setType}
        testID="feedback-type"
      />
      <Form>
        <Field
          label={t('feedbackSubjectLabel')}
          placeholder={t('feedbackSubjectPlaceholder')}
          value={subject}
          onChangeText={setSubject}
          maxLength={200}
          editable={!busy}
          testID="feedback-subject"
        />
        <Field
          label={t('feedbackContentLabel')}
          placeholder={t('feedbackContentPlaceholder')}
          value={content}
          onChangeText={setContent}
          maxLength={5000}
          multiline
          editable={!busy}
          testID="feedback-content"
        />
      </Form>
      <Pictures files={files} onChange={setFiles} disabled={busy} />
      <Form>
        <Button
          title={t(busy ? 'feedbackSubmitting' : 'feedbackSubmit')}
          disabled={busy || subject.trim().length < 3 || content.trim().length < 10}
          onPress={() => void send()}
          testID="feedback-send"
        />
      </Form>
    </>
  );
}

type TicketProps = PartProps & Opened & { onReply: (reply: FeedbackReply) => void };

function Ticket({ ticket, replies, requests, onDraft, onReply, onDone }: TicketProps) {
  const { t } = useTranslation('settings');
  const styles = useStyles();
  const confirm = useConfirm();
  const { busy, isCurrent, run } = requests;
  const [content, setContent] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const unsaved = !!content || files.length > 0;
  useEffect(() => onDraft(unsaved), [onDraft, unsaved]);

  const reply = () =>
    run(t('feedbackReplyError'), async () => {
      const { data, error } = await addFeedbackReply(ticket.id, content.trim(), files);
      if (!isCurrent()) return;
      if (!data) throw new Error(error);
      onReply(data);
      setContent('');
      setFiles([]);
    });
  const remove = async () => {
    const sure = await confirm({
      message: t('feedbackDeleteConfirm'),
      confirmLabel: t('feedbackDelete'),
      danger: true,
    });
    if (!sure) return;
    await run(t('feedbackDeleteError'), async () => {
      const res = await deleteFeedbackTicket(ticket.id);
      if (!isCurrent()) return;
      if (!res.success) throw new Error(res.error);
      await onDone(t('feedbackDeleteSuccess'));
    });
  };

  return (
    <>
      <Heading>{ticket.subject}</Heading>
      <Note>
        {[
          t(`feedbackType_${ticket.type}`),
          t(`feedbackStatus_${ticket.status}`),
          formatDateTime(ticket.created_at),
        ].join(' · ')}
      </Note>
      <View style={styles.entry}>
        <Text selectable style={styles.text}>
          {ticket.content}
        </Text>
        <Attached files={ticket.attachments} />
      </View>
      {replies.map((entry) => (
        <View key={entry.id} style={styles.entry} testID={`feedback-reply-${entry.id}`}>
          <Text style={styles.author}>
            {entry.display_name || entry.username}
            {entry.is_admin && ` · ${t('feedbackAdminBadge')}`}
          </Text>
          <Text style={styles.small}>{formatDateTime(entry.created_at)}</Text>
          <Text selectable style={styles.text}>
            {entry.content}
          </Text>
          <Attached files={entry.attachments} />
        </View>
      ))}
      {ticket.status !== 'closed' && (
        <>
          <Form>
            <Field
              label={t('feedbackReplyPlaceholder')}
              value={content}
              onChangeText={setContent}
              maxLength={5000}
              multiline
              editable={!busy}
              testID="feedback-reply"
            />
          </Form>
          <Pictures files={files} onChange={setFiles} disabled={busy} />
          <Form>
            <Button
              title={t(busy ? 'feedbackSending' : 'feedbackSendReply')}
              disabled={busy || !content.trim()}
              onPress={() => void reply()}
              testID="feedback-reply-send"
            />
          </Form>
        </>
      )}
      <Form>
        <Button
          title={t('feedbackDelete')}
          kind="danger"
          disabled={busy}
          onPress={() => void remove()}
          testID="feedback-delete"
        />
      </Form>
    </>
  );
}

type PicturesProps = { files: File[]; onChange: (files: File[]) => void; disabled: boolean };

function Pictures({ files, onChange, disabled }: PicturesProps) {
  const { t } = useTranslation(['settings', 'phone', 'common']);
  const [problem, setProblem] = useState('');
  const add = async () => {
    setProblem('');
    try {
      const picked = await pickPictures(maxPictures - files.length);
      const all = [...files, ...picked.filter(({ type }) => pictureTypes.includes(type))];
      if (all.length > maxPictures) setProblem(t('feedbackMaxFiles'));
      onChange(all.slice(0, maxPictures));
    } catch {
      setProblem(t('phone:preferences.picturesFailed'));
    }
  };
  return (
    <>
      <Note>{t('feedbackAttachmentsLabel')}</Note>
      {files.map((file, index) => (
        <Row
          key={`${file.name}-${index}`}
          title={file.name}
          end={
            <IconButton
              icon="close"
              label={t('common:remove')}
              disabled={disabled}
              onPress={() => onChange(files.filter((other) => other !== file))}
              testID={`picture-drop-${index}`}
            />
          }
        />
      ))}
      {!!problem && (
        <Note problem testID="pictures-problem">
          {problem}
        </Note>
      )}
      {files.length < maxPictures && (
        <Form>
          <Button
            title={t('feedbackAddImage')}
            kind="plain"
            disabled={disabled}
            onPress={() => void add()}
            testID="picture-add"
          />
        </Form>
      )}
    </>
  );
}

/** Pictures grow when tapped; a diagnostics log is only named. */
function Attached({ files = [] }: { files?: FeedbackAttachment[] }) {
  const styles = useStyles();
  const [large, setLarge] = useState<string>();
  return (
    <>
      {files.map(({ id, filename, file_url }) =>
        /\.(jpe?g|png|gif|webp)$/i.test(filename) ? (
          <Pressable
            key={id}
            accessibilityRole="imagebutton"
            accessibilityLabel={filename}
            onPress={() => setLarge(large === id ? undefined : id)}
            testID={`feedback-picture-${id}`}
          >
            <Image
              accessibilityIgnoresInvertColors
              source={assetSource(file_url)}
              resizeMode="contain"
              style={[styles.picture, large === id && styles.large]}
            />
          </Pressable>
        ) : (
          <Text key={id} style={styles.small}>
            {filename}
          </Text>
        ),
      )}
    </>
  );
}

const useStyles = themed((theme) => ({
  entry: {
    marginHorizontal: space[4],
    marginBottom: space[3],
    padding: space[3],
    gap: space[1],
    borderRadius: radius.field,
    backgroundColor: theme.field,
  },
  author: { color: theme.title, fontSize: 15, fontWeight: '700' },
  text: { color: theme.text, fontSize: 16 },
  small: { color: theme.muted, fontSize: 13 },
  picture: { width: '100%', height: 140 },
  large: { height: 420 },
}));
