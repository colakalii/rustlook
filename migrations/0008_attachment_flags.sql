-- 0.3.2: "satır içi" artık yalnızca gövdede gösterilen cid görselleri demek.
-- Önceden inline işaretli PDF vb. ekler (Apple Mail) listede ataç göstermiyordu.
UPDATE attachments SET disposition = 'attachment'
 WHERE disposition = 'inline'
   AND (content_id IS NULL OR content_type NOT LIKE 'image/%');

UPDATE messages SET has_attachments = 1
 WHERE has_attachments = 0
   AND EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = messages.id AND a.disposition = 'attachment');

UPDATE threads SET has_attachments = 1
 WHERE has_attachments = 0
   AND EXISTS (SELECT 1 FROM messages m WHERE m.thread_id = threads.id AND m.has_attachments = 1 AND m.is_pending_delete = 0);
