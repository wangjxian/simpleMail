CREATE INDEX IF NOT EXISTS idx_mf_folder_msg ON message_folders(folder_id, message_id);
CREATE INDEX IF NOT EXISTS idx_messages_received_id ON messages(received_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_messages_unread_received_id ON messages(received_at DESC, id DESC) WHERE is_read = 0;
CREATE INDEX IF NOT EXISTS idx_messages_starred_received_id ON messages(received_at DESC, id DESC) WHERE is_starred = 1;
CREATE INDEX IF NOT EXISTS idx_messages_att_received_id ON messages(received_at DESC, id DESC) WHERE has_attachments = 1;
CREATE INDEX IF NOT EXISTS idx_folders_role ON folders(role, id) WHERE role IS NOT NULL;
