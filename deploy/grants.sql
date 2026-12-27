GRANT USAGE ON SCHEMA public TO tg_runtime;
GRANT SELECT, INSERT ON accounts, messages, inbox TO tg_runtime;
GRANT UPDATE (display_name, pts, sends, send_window) ON accounts TO tg_runtime;
GRANT SELECT, INSERT, UPDATE, DELETE ON devices TO tg_runtime;
GRANT INSERT ON audit TO tg_runtime;
GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO tg_runtime;
GRANT SELECT,INSERT ON rooms,members,files,posts,receipts,read_updates TO tg_runtime;
GRANT UPDATE(last_id) ON rooms TO tg_runtime;
GRANT UPDATE(through_id) ON receipts TO tg_runtime;
