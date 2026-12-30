//! Telegram direct dialogs and durable updates. Never pass an unbounded recursive peer, vector or
//! string length from the network to the generated schema decoder.
use crate::{Error, now};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use tl::{Deserializable, Identifiable, Serializable, functions as f, types as t};
type Result<T> = std::result::Result<T, Error>;

#[derive(Default)]
struct Output(Vec<u8>);
impl Output {
    fn put(&mut self, v: impl Serializable) {
        v.serialize(&mut |b| self.0.extend_from_slice(b));
    }
    fn vector(&mut self, len: usize) {
        self.put(0x1cb5c415u32);
        self.put(len as i32);
    }
    fn peer(&mut self, id: i64) {
        if id < 0 {
            self.put(0x36c6019au32);
            self.put(-id)
        } else {
            self.put(t::PeerUser::CONSTRUCTOR_ID);
            self.put(id);
        }
    }
    fn group(&mut self, id: i64, title: &str, count: i32, date: i32) {
        self.put(0x41cbf256u32);
        self.put(1i32 << 18); // default_banned_rights is required by Android for ordinary groups.
        self.put(id);
        self.put(title.to_owned());
        self.put(0x37c1011cu32);
        self.put(count);
        self.put(date);
        self.put(1i32);
        self.put(0x9f120418u32);
        self.put((1i32 << 10) | (1 << 15) | (1 << 17)); // fixed membership, title and pins
        self.put(0i32);
    }
    fn users(&mut self, me: i64, users: BTreeMap<i64, String>) {
        self.vector(users.len());
        for (id, name) in users {
            self.put(t::User::CONSTRUCTOR_ID);
            let bot = id >= crate::bots::FIRST;
            self.put(3 | ((bot as i32) << 14) | if id == me { 1 << 10 } else { 0 });
            self.put(0i32);
            self.put(id);
            self.put(0i64); // All active employees are discoverable within one deployment.
            self.put(name);
            if bot {
                self.put(1i32);
            }
        }
    }
    fn state(&mut self, pts: i32, unread: i32) {
        self.put(t::updates::State::CONSTRUCTOR_ID);
        self.put(pts);
        self.put(0i32);
        self.put(now() as i32);
        self.put(0i32);
        self.put(unread);
    }
    fn messages(&mut self, me: i64, rows: &[Message], difference: bool) {
        self.page(
            me,
            rows,
            &[],
            &[],
            if difference {
                Page::Changes(&[])
            } else {
                Page::History
            },
        );
    }
    fn message(&mut self, me: i64, row: &Message) {
        let reactions = row.mine.is_some() || !row.theirs.is_empty();
        self.put(t::Message::CONSTRUCTOR_ID);
        self.put(
            256 | ((row.keyboard.is_some() as i32) << 6)
                | ((row.sender == me) as i32) << 1
                | (row.reply.is_some() as i32) << 3
                | (row.edited.is_some() as i32) << 15
                | (reactions as i32) << 20,
        );
        self.put(0i32);
        self.put(row.pts);
        self.peer(row.sender);
        self.peer(row.recipient);
        if let Some(id) = row.reply {
            self.put(0xddb5ab75u32);
            self.put(16i32);
            self.put(id);
        }
        self.put(row.sent_at);
        self.put(row.body.clone());
        if let Some(k) = &row.keyboard {
            self.put(0xb2b15770u32);
            self.put(0i32);
            let rows = k["inline_keyboard"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            self.vector(rows.len());
            for row in rows {
                self.put(0x19420af6u32);
                let buttons = row.as_array().map(Vec::as_slice).unwrap_or_default();
                self.vector(buttons.len());
                for b in buttons {
                    self.put(0x11c1a322u32);
                    self.put(0i32);
                    self.put(b["text"].as_str().unwrap_or_default().to_owned());
                    if let Some(url) = b["url"].as_str() {
                        self.put(0xeca4f8d4u32);
                        self.put(url.to_owned());
                    } else {
                        self.put(0x2955bc38u32);
                        self.put(0i32);
                        self.put(b["callback_data"].as_str().unwrap_or_default().to_owned());
                    }
                }
            }
        }
        if let Some(date) = row.edited {
            self.put(date);
        }
        if reactions {
            self.put(0x0a339f0bu32);
            self.put(0i32);
            let mut counts = BTreeMap::new();
            for emoji in row.mine.iter().chain(row.theirs.iter()) {
                *counts.entry(emoji).or_insert(0i32) += 1;
            }
            self.vector(counts.len());
            for (emoji, count) in counts {
                self.put(0xa3d1cb80u32);
                let chosen = Some(emoji) == row.mine.as_ref();
                self.put(chosen as i32);
                if chosen {
                    self.put(0i32);
                }
                self.put(0x1b2286b8u32);
                self.put(emoji.clone());
                self.put(count);
            }
        }
    }
    fn update(&mut self, me: i64, row: &Message) {
        self.put(0xe40370a3u32);
        self.message(me, row);
        self.put(row.change_pts.expect("journal pts"));
        self.put(1i32);
    }
    fn page(
        &mut self,
        me: i64,
        rows: &[Message],
        receipts: &[Receipt],
        changes: &[Message],
        page: Page,
    ) {
        self.vector(rows.len());
        let mut users = BTreeMap::new();
        let mut chats = BTreeMap::new();
        for row in rows {
            self.message(me, row);
            if let Some(title) = &row.title {
                chats.insert(-row.peer, (title, row.participants, row.sent_at));
                users.insert(row.sender, row.display_name.clone());
            } else {
                users.insert(
                    if row.peer < 0 { row.sender } else { row.peer },
                    row.display_name.clone(),
                );
            }
        }
        match page {
            Page::History => self.vector(0),
            Page::Dialogs => {}
            Page::Changes(deleted) => {
                self.vector(0);
                enum Event<'a> {
                    Read(&'a Receipt),
                    Edit(&'a Message),
                    Delete(i32),
                }
                let mut events = Vec::with_capacity(receipts.len() + changes.len() + deleted.len());
                events.extend(receipts.iter().map(|r| (r.pts, Event::Read(r))));
                events.extend(
                    changes
                        .iter()
                        .map(|r| (r.change_pts.unwrap_or_default(), Event::Edit(r))),
                );
                events.extend(deleted.iter().map(|&(pts, id)| (pts, Event::Delete(id))));
                events.sort_by_key(|e| e.0);
                self.vector(events.len());
                for (pts, event) in events {
                    match event {
                        Event::Delete(id) => {
                            self.put(t::UpdateDeleteMessages::CONSTRUCTOR_ID);
                            self.vector(1);
                            self.put(id);
                            self.put(pts);
                            self.put(1i32);
                        }
                        Event::Read(r) => {
                            if r.outgoing {
                                self.put(0x2f2f21bfu32)
                            } else {
                                self.put(0x9e84bc99u32);
                                self.put(0i32)
                            }
                            self.peer(r.peer);
                            self.put(r.through_id);
                            if !r.outgoing {
                                self.put(r.unread)
                            }
                            self.put(r.pts);
                            self.put(1i32);
                            if r.peer > 0 {
                                users.insert(r.peer, r.display_name.clone());
                            }
                        }
                        Event::Edit(row) => {
                            self.update(me, row);
                            users.insert(
                                if row.peer < 0 { row.sender } else { row.peer },
                                row.display_name.clone(),
                            );
                        }
                    }
                }
            }
        }
        self.vector(chats.len());
        for (id, (title, count, date)) in chats {
            self.group(id, title, count, date);
        }
        self.users(me, users);
    }
}
pub fn error(code: i32, msg: &str) -> Vec<u8> {
    let mut out = Output::default();
    out.put(0x2144ca19u32);
    out.put(code);
    out.put(msg.to_owned());
    out.0
}

fn word(b: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(offset..offset + 4)
            .ok_or(Error::Bad)?
            .try_into()
            .unwrap(),
    ))
}
fn string_bound(data: &[u8], offset: usize) -> Result<()> {
    let prefix = word(data, offset)?;
    let n = match prefix & 255 {
        255 => return Err(Error::Bad),
        254 => prefix >> 8,
        x => x,
    };
    if n as usize > data.len() - offset || n > 16384 {
        return Err(Error::Bad);
    }
    Ok(())
}
fn parse<T: Deserializable + Serializable>(data: &[u8]) -> Result<T> {
    let value = T::from_bytes(&data[4..]).map_err(|_| Error::Bad)?;
    if value.to_bytes() != data {
        return Err(Error::Bad);
    }
    Ok(value)
}
fn peer_size(constructor: u32) -> Result<usize> {
    match constructor {
        t::InputPeerSelf::CONSTRUCTOR_ID => Ok(4),
        t::InputPeerUser::CONSTRUCTOR_ID => Ok(20),
        0x35a95cb9 => Ok(12),
        _ => Err(Error::Bad),
    }
}
fn peer(p: tl::enums::InputPeer, me: i64) -> Result<i64> {
    match p {
        tl::enums::InputPeer::Chat(c) if c.chat_id > 0 => Ok(-c.chat_id),
        tl::enums::InputPeer::PeerSelf => Ok(me),
        tl::enums::InputPeer::User(u) if u.user_id > 0 && u.access_hash == 0 => Ok(u.user_id),
        _ => Err(Error::Rpc(400, "PEER_ID_INVALID")),
    }
}

enum Page<'a> {
    History,
    Dialogs,
    Changes(&'a [(i32, i32)]),
}
#[derive(sqlx::FromRow)]
struct Receipt {
    peer: i64,
    display_name: String,
    pts: i32,
    outgoing: bool,
    through_id: i32,
    unread: i32,
}
#[derive(sqlx::FromRow, Default)]
struct Message {
    pts: i32,
    peer: i64,
    sender: i64,
    recipient: i64,
    sent_at: i32,
    body: String,
    reply: Option<i32>,
    edited: Option<i32>,
    keyboard: Option<serde_json::Value>,
    mine: Option<String>,
    theirs: Vec<String>,
    change_pts: Option<i32>,
    title: Option<String>,
    participants: i32,
    display_name: String,
}
const READ: &str = "SELECT i.*,NULL::integer change_pts FROM timeline i WHERE i.owner_id=$1";

pub fn cursor(data: &[u8]) -> Option<i32> {
    if word(data, 0).ok()? != f::updates::GetDifference::CONSTRUCTOR_ID {
        return None;
    }
    let request: f::updates::GetDifference = parse(data).ok()?;
    Some(request.pts)
}

fn unwrap_init(mut data: &[u8], layer: i32) -> Result<&[u8]> {
    if word(data, 0)? == 0xda9b0d0d {
        if word(data, 4)? != layer as u32 {
            return Err(Error::Rpc(400, "LAYER_INVALID"));
        }
        data = &data[8..];
    }
    if word(data, 0)? == 0xc1cd5ea9 {
        if word(data, 4)? != 0 {
            return Err(Error::Bad);
        }
        let mut offset = 12;
        for _ in 0..6 {
            string_bound(data, offset)?;
            let p = word(data, offset)?;
            let size = if p & 255 == 254 {
                (p >> 8) + 4
            } else {
                (p & 255) + 1
            };
            offset += (size as usize).next_multiple_of(4);
        }
        data = data.get(offset..).ok_or(Error::Bad)?;
    }
    Ok(data)
}

// Reconstruct the unread count at the page boundary, even when another
// device has advanced its read marker since the snapshot.
async fn unread_at(db: &mut PgConnection, me: i64, pts: i32) -> Result<i32> {
    Ok(sqlx::query_scalar(
        "WITH markers AS (
 SELECT peer,max(through_id) AS last_read FROM read_updates
 WHERE owner_id=$1 AND NOT outgoing AND pts<=$2 GROUP BY peer)
 SELECT ((SELECT count(*) FROM timeline g WHERE owner_id=$1 AND peer<0 AND sender<>$1 AND pts<=$2
 AND pts>coalesce((SELECT max(through_id) FROM group_reads WHERE owner_id=$1 AND room=-g.peer AND pts<=$2),0)) + count(*))::integer FROM live_inbox i LEFT JOIN markers m USING(peer)
 WHERE i.owner_id=$1 AND i.sender<>$1 AND i.sender=i.peer AND i.pts<= $2 AND i.pts>coalesce(m.last_read,0)",
    )
    .bind(me)
    .bind(pts)
    .fetch_one(db)
    .await?)
}

async fn dialog_rows(
    out: &mut Output,
    db: &mut PgConnection,
    me: i64,
    rows: &[Message],
) -> Result<()> {
    out.vector(rows.len());
    let peers: Vec<i64> = rows.iter().map(|r| r.peer).collect();
    let states:Vec<(i32,i32,i32)>=sqlx::query_as(
               "SELECT CASE WHEN p.id<0 THEN coalesce((SELECT pts FROM live_delivery WHERE owner_id=$1 AND room=-p.id AND post_id=r.through_id),0) ELSE coalesce(r.through_id,0) END,
                 coalesce((SELECT i.pts FROM live_inbox i JOIN inbox other USING(sender,random_id)
                     WHERE other.owner_id=p.id AND other.pts=o.through_id AND i.owner_id=$1),0),
                 CASE WHEN p.id<0 THEN (SELECT count(*)::int FROM visible_posts WHERE viewer=$1 AND room=-p.id AND sender<>$1 AND id>coalesce(r.through_id,0))
                 ELSE (SELECT count(*)::int FROM live_inbox i WHERE i.owner_id=$1 AND i.peer=p.id AND i.sender<>$1 AND i.sender=p.id AND i.pts>coalesce(r.through_id,0)) END
                FROM unnest($2::bigint[]) WITH ORDINALITY p(id,n)
                LEFT JOIN receipts r ON r.owner_id=$1 AND r.peer=p.id
                LEFT JOIN receipts o ON o.owner_id=p.id AND o.peer=$1 ORDER BY p.n")
               .bind(me).bind(peers).fetch_all(&mut *db).await?;
    for (row, (inbox, outbox, unread)) in rows.iter().zip(states) {
        out.put(t::Dialog::CONSTRUCTOR_ID);
        out.put(0i32);
        out.peer(row.peer);
        for num in [row.pts, inbox, outbox, unread, 0, 0, 0] {
            out.put(num)
        }
        out.put(0x99622c0cu32);
        out.put(0i32);
    }
    out.page(me, rows, &[], &[], Page::Dialogs);
    Ok(())
}

async fn empty_peer(out: &mut Output, db: &mut PgConnection, me: i64, id: i64) -> Result<()> {
    if id < 0 {
        let (title,count):(String,i32)=sqlx::query_as("SELECT title,(SELECT count(*)::int FROM members WHERE room=r.id) FROM rooms r JOIN members b ON b.room=r.id WHERE r.id=$1 AND NOT r.broadcast AND b.member=$2")
            .bind(-id).bind(me).fetch_optional(db).await?.ok_or(Error::Rpc(400,"PEER_ID_INVALID"))?;
        empty_dialog(out, id);
        out.vector(1);
        out.group(-id, &title, count, now() as i32);
        out.vector(0);
        return Ok(());
    }
    let name: String = sqlx::query_scalar(
        "SELECT display_name FROM accounts WHERE id=$2 AND enabled AND directory_active
        AND issuer=(SELECT issuer FROM accounts WHERE id=$1)",
    )
    .bind(me)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Rpc(400, "PEER_ID_INVALID"))?;
    empty_dialog(out, id);
    out.vector(0);
    out.users(me, [(id, name)].into_iter().collect());
    Ok(())
}
fn empty_dialog(out: &mut Output, id: i64) {
    out.vector(1);
    out.put(t::Dialog::CONSTRUCTOR_ID);
    out.put(0i32);
    out.peer(id);
    for _ in 0..7 {
        out.put(0i32);
    }
    out.put(0x99622c0cu32);
    out.put(0i32);
    out.vector(0);
}

pub async fn dispatch(
    db: &mut PgConnection,
    me: i64,
    kid: i64,
    layer: i32,
    data: &[u8],
) -> Result<Vec<u8>> {
    let mut out = Output::default();
    let data = unwrap_init(data, layer)?;
    // Android still serializes the legacy flags/pts/[total_limit]/date/qts form.
    let normalized;
    let data = if layer == 237 && word(data, 0)? == 0x25939651 {
        let flags = word(data, 4)?;
        if flags > 1 || data.len() != 20 + 4 * flags as usize {
            return Err(Error::Bad);
        }
        normalized = f::updates::GetDifference {
            pts: word(data, 8)? as i32,
            pts_limit: None,
            pts_total_limit: None,
            date: word(data, data.len() - 8)? as i32,
            qts: word(data, data.len() - 4)? as i32,
            qts_limit: None,
        }
        .to_bytes();
        normalized.as_slice()
    } else {
        data
    };
    match word(data, 0)? {
        0x9342ca07 => {
            if word(data, 4)? != 1 || peer_size(word(data, 8)?)? != 20 || data.len() < 36 {
                return Err(Error::Bad);
            }
            let bot = peer(
                tl::enums::InputPeer::from_bytes(&data[8..28]).map_err(|_| Error::Bad)?,
                me,
            )?;
            let (payload, end) = read_text(data, 32)?;
            if end != data.len() {
                return Err(Error::Bad);
            }
            crate::bots::callback(db, me, bot, word(data, 28)? as i32, &payload).await?;
            out.put(0x36585ea4u32);
            out.put(0i32);
            out.put(0i32);
        }
        0x70b9dc01 => {
            let (text, end) = read_text(data, 4)?;
            if end != data.len() {
                return Err(Error::Bad);
            }
            let result = crate::workspace::work(db, me, kid, &text)
                .await
                .map_err(|e| match e {
                    Error::Denied => Error::Rpc(403, "ACCESS_DENIED"),
                    other => other,
                })?;
            out.put(0x7d748d04u32);
            out.put(result);
        }
        f::help::GetConfig::CONSTRUCTOR_ID if data.len() == 4 => {
            // This private deployment has one logical DC. Keep the enrolled
            // endpoint, with no public Telegram addresses or DNS fallbacks.
            let date = now() as i32;
            out.put(t::Config::CONSTRUCTOR_ID);
            out.put(t::Config {
                date,
                expires: date + 300,
                this_dc: 1,
                test_mode: false,
                dc_options: vec![],
                dc_txt_domain_name: String::new(),
                me_url_prefix: String::new(),
                default_p2p_contacts: false,
                preload_featured_stickers: false,
                revoke_pm_inbox: false,
                blocked_mode: false,
                force_try_ipv6: false,
                fpnv_allowed: false,
                chat_size_max: 500,
                megagroup_size_max: 500,
                forwarded_count_max: 0,
                online_update_period_ms: 30000,
                offline_blur_timeout_ms: 5000,
                offline_idle_timeout_ms: 30000,
                online_cloud_timeout_ms: 30000,
                notify_cloud_delay_ms: 1000,
                notify_default_delay_ms: 1000,
                push_chat_period_ms: 60000,
                push_chat_limit: 0,
                edit_time_limit: 0,
                revoke_time_limit: 0,
                revoke_pm_time_limit: 0,
                rating_e_decay: 0,
                stickers_recent_limit: 0,
                channels_read_media_period: 0,
                tmp_sessions: None,
                call_receive_timeout_ms: 0,
                call_ring_timeout_ms: 0,
                call_connect_timeout_ms: 0,
                call_packet_timeout_ms: 0,
                autoupdate_url_prefix: None,
                gif_search_username: None,
                venue_search_username: None,
                img_search_username: None,
                static_maps_provider: None,
                caption_length_max: 4096,
                message_length_max: 4096,
                webfile_dc_id: 1,
                suggested_lang_code: None,
                lang_pack_version: None,
                base_lang_pack_version: None,
                reactions_default: None,
                autologin_token: None,
            });
        }
        f::help::GetNearestDc::CONSTRUCTOR_ID if data.len() == 4 => {
            out.put(t::NearestDc::CONSTRUCTOR_ID);
            out.put("".to_string());
            out.put(1i32);
            out.put(1i32);
        }
        f::users::GetUsers::CONSTRUCTOR_ID
            if data.len() == 16
                && word(data, 4)? == 0x1cb5c415
                && word(data, 8)? == 1
                && word(data, 12)? == 0xf7c1b13f =>
        {
            let name: String = sqlx::query_scalar("SELECT display_name FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(db)
                .await?;
            out.users(me, [(me, name)].into_iter().collect());
        }
        f::contacts::GetContacts::CONSTRUCTOR_ID => {
            let _: f::contacts::GetContacts = parse(data)?;
            let entries:Vec<(i64,String,bool)>=sqlx::query_as("SELECT id,display_name,
                  issuer<>'opx:community' OR EXISTS(SELECT 1 FROM personal_contacts WHERE owner_id=accounts.id AND contact=$1) FROM accounts
                  WHERE issuer=(SELECT issuer FROM accounts WHERE id=$1) AND enabled AND directory_active AND id<1000000000000 AND id<>$1
                  AND (issuer<>'opx:community' OR EXISTS(SELECT 1 FROM personal_contacts WHERE owner_id=$1 AND contact=accounts.id)) ORDER BY id LIMIT 1000")
                   .bind(me).fetch_all(db).await?;
            out.put(t::contacts::Contacts::CONSTRUCTOR_ID);
            out.vector(entries.len());
            for (id, _, mutual) in &entries {
                out.put(t::Contact::CONSTRUCTOR_ID);
                out.put(*id);
                out.put(*mutual)
            }
            out.put(entries.len() as i32);
            out.users(
                me,
                entries
                    .into_iter()
                    .map(|(id, name, _)| (id, name))
                    .collect(),
            );
        }
        f::messages::DeleteMessages::CONSTRUCTOR_ID => {
            if word(data, 4)? > 1 || !(1..=100).contains(&word(data, 12)?) {
                return Err(Error::Bad);
            }
            let req: f::messages::DeleteMessages = parse(data)?;
            let (pts, count) = delete_messages(db, me, req.id, req.revoke).await?;
            out.put(t::messages::AffectedMessages::CONSTRUCTOR_ID);
            out.put(pts);
            out.put(count);
        }
        f::messages::ReadHistory::CONSTRUCTOR_ID => {
            peer_size(word(data, 4)?)?;
            let req: f::messages::ReadHistory = parse(data)?;
            let to = peer(req.peer, me)?;
            // Telegram may mark a local, not-yet-acknowledged self message.
            // There is no remote receipt or unread state to advance.
            if to == me {
                let pts: i32 = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                    .bind(me)
                    .fetch_one(db)
                    .await?;
                out.put(t::messages::AffectedMessages::CONSTRUCTOR_ID);
                out.put(pts);
                out.put(0i32);
                return Ok(out.0);
            }
            if to < 0 {
                let post:i32=sqlx::query_scalar("SELECT post_id FROM live_delivery WHERE owner_id=$1 AND room=-($2::bigint) AND ($3=0 OR pts<=$3) ORDER BY pts DESC LIMIT 1")
                .bind(me).bind(to).bind(req.max_id).fetch_optional(&mut *db).await?.ok_or(Error::Bad)?;
                let (pts, count) = crate::workspace::read(db, me, to, post).await?;
                out.put(t::messages::AffectedMessages::CONSTRUCTOR_ID);
                out.put(pts);
                out.put(count);
                return Ok(out.0);
            }
            let through: Option<i32> = sqlx::query_scalar(
                "SELECT max(pts) FROM live_inbox WHERE owner_id=$1 AND peer=$2 AND ($3=0 OR pts<=$3)",
            )
            .bind(me)
            .bind(to)
            .bind(req.max_id)
            .fetch_one(&mut *db)
            .await?;
            let (pts, count) =
                crate::workspace::read(db, me, to, through.ok_or(Error::Bad)?).await?;
            out.put(t::messages::AffectedMessages::CONSTRUCTOR_ID);
            out.put(pts);
            out.put(count);
        }
        // Android asks for one peer's read markers before loading the first
        // history page. Validate the vector and non-recursive peer before parsing.
        0xe470bcfd if layer == 237 => {
            if word(data, 4)? != 0x1cb5c415
                || word(data, 8)? != 1
                || word(data, 12)? != 0xfcaafeb7
                || data.len() != 16 + peer_size(word(data, 16)?)?
            {
                return Err(Error::Bad);
            }
            let input = tl::enums::InputPeer::from_bytes(&data[16..]).map_err(|_| Error::Bad)?;
            let id = peer(input, me)?;
            let pts = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(&mut *db)
                .await?;
            let rows = sqlx::query_as::<_, Message>(&format!(
                "{READ} AND i.peer=$2 AND i.pts<=$3 ORDER BY i.pts DESC LIMIT 1"
            ))
            .bind(me)
            .bind(id)
            .bind(pts)
            .fetch_all(&mut *db)
            .await?;
            out.put(0xa749f3e5u32);
            out.put(0i32);
            if rows.is_empty() {
                empty_peer(&mut out, db, me, id).await?;
            } else {
                dialog_rows(&mut out, db, me, &rows).await?;
            }
            out.state(pts, unread_at(db, me, pts).await?);
        }
        // The Android controller awaits both the pinned list and regular
        // dialogs on a reset, even on servers without pinning or archives.
        0xd6b94df2 if layer == 237 && data.len() == 8 && word(data, 4)? <= 1 => {
            let pts = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(&mut *db)
                .await?;
            out.put(0xa749f3e5u32);
            out.put(0i32);
            for _ in 0..4 {
                out.vector(0);
            }
            out.state(pts, unread_at(db, me, pts).await?);
        }
        0xefd48c89 if layer == 237 && data.len() == 4 => {
            out.put(0x2ad93719u32);
            out.put(0i32);
            out.vector(1);
            out.put(0x363293aeu32);
        }
        f::messages::GetDialogs::CONSTRUCTOR_ID => {
            let flags = word(data, 4)?;
            let offset = if flags & 2 == 0 { 16 } else { 20 };
            if flags & !3 != 0
                || !matches!(
                    word(data, offset)?,
                    0x35a95cb9 | 0x7f3b18ea | 0xdde8a54c | t::InputPeerSelf::CONSTRUCTOR_ID
                )
            {
                return Err(Error::Bad);
            }
            let req: f::messages::GetDialogs = parse(data)?;
            if layer == 237 && req.folder_id == Some(1) {
                out.put(t::messages::Dialogs::CONSTRUCTOR_ID);
                out.put(0i32);
                for _ in 0..4 {
                    out.vector(0);
                }
                return Ok(out.0);
            }
            if req.folder_id.unwrap_or(0) != 0 {
                return Err(Error::Rpc(400, "FOLDER_ID_INVALID"));
            }
            if req.limit <= 0 || req.offset_id < 0 || req.offset_date < 0 || req.hash != 0 {
                return Err(Error::Bad);
            }
            let rows: Vec<Message> = sqlx::query_as(&format!(
                "{READ} AND i.pts=(SELECT max(pts) FROM timeline WHERE owner_id=$1 AND peer=i.peer)
                AND ($2=0 OR i.pts<$2) AND ($3=0 OR i.sent_at<=$3) ORDER BY i.pts DESC LIMIT $4"
            ))
            .bind(me)
            .bind(req.offset_id)
            .bind(req.offset_date)
            .bind(req.limit.min(100) as i64)
            .fetch_all(&mut *db)
            .await?;
            if layer == 233 {
                out.put(0x15ba6c40u32)
            } else {
                out.put(t::messages::Dialogs::CONSTRUCTOR_ID);
                out.put(0i32)
            }
            if layer == 237 && rows.is_empty() && req.offset_id == 0 && req.offset_date == 0 {
                empty_peer(&mut out, db, me, me).await?;
                return Ok(out.0);
            }
            dialog_rows(&mut out, db, me, &rows).await?;
        }
        0xb106e66c | 0xd30d78d4 => return mutate(db, me, data).await,
        0x29ee847a => {
            if word(data, 4)? != 0 {
                return Err(Error::Bad);
            }
            let off = 8 + peer_size(word(data, 8)?)?;
            let (_, next) = read_text(data, off)?;
            if word(data, next)? != 0x57e2f66c {
                return Err(Error::Bad);
            }
            let req: f::messages::Search = parse(data)?;
            let to = peer(req.peer, me)?;
            if req.q.contains('\0') || req.q.len() > 512 || req.limit <= 0 {
                return Err(Error::Bad);
            }
            let rows = sqlx::query_as::<_, Message>(&format!(
                "{READ} AND i.peer=$2 AND strpos(lower(i.body),lower($3))>0
                AND ($4=0 OR i.pts<$4) AND ($5=0 OR i.sent_at>=$5) AND ($6=0 OR i.sent_at<=$6)
                ORDER BY i.pts DESC LIMIT $7"
            ))
            .bind(me)
            .bind(to)
            .bind(req.q)
            .bind(req.offset_id)
            .bind(req.min_date)
            .bind(req.max_date)
            .bind(req.limit.min(100))
            .fetch_all(db)
            .await?;
            out.put(t::messages::Messages::CONSTRUCTOR_ID);
            out.messages(me, &rows, false);
        }
        f::messages::SendMessage::CONSTRUCTOR_ID => {
            if word(data, 4)? & !0xe3 != 0 {
                return Err(Error::Bad);
            }
            let mut offset = 8 + peer_size(word(data, 8)?)?;
            let reply = if word(data, 4)? & 1 != 0 {
                if word(data, offset)? != 0x75c1ad70 || word(data, offset + 4)? != 0 {
                    return Err(Error::Bad);
                }
                offset += 12;
                Some(word(data, offset - 4)? as i32)
            } else {
                None
            };
            string_bound(data, offset)?;
            let req: f::messages::SendMessage = parse(data)?;
            let to = peer(req.peer, me)?;
            let (pts, date) = if to < 0 {
                crate::workspace::group_send(db, me, to, req.random_id, req.message, reply).await?
            } else {
                send(db, me, to, req.random_id, &req.message, None, reply).await?
            };
            out.put(t::UpdateShortSentMessage::CONSTRUCTOR_ID);
            out.put(2i32);
            out.put(pts);
            out.put(pts);
            out.put(1i32);
            out.put(date);
        }
        f::messages::GetHistory::CONSTRUCTOR_ID => {
            peer_size(word(data, 4)?)?;
            let req: f::messages::GetHistory = parse(data)?;
            let to = peer(req.peer, me)?;
            if (req.add_offset != 0 && (layer != 237 || !(-101..0).contains(&req.add_offset)))
                || req.hash != 0
                || req.limit <= 0
                || req.min_id < 0
                || req.offset_id < 0
                || req.max_id < 0
                || req.offset_date < 0
            {
                return Err(Error::Bad);
            }
            let upper = [req.offset_id, req.max_id]
                .into_iter()
                .filter(|id| *id > 0)
                .min()
                .unwrap_or(i32::MAX);
            // Around-message and forward pagination count actual messages, skipping pts used for read receipts.
            let upper = if req.add_offset < 0 && req.offset_id > 0 {
                let boundary:Option<i32>=sqlx::query_scalar("SELECT pts FROM timeline WHERE owner_id=$1 AND peer=$2 AND pts>=$3 ORDER BY pts OFFSET $4 LIMIT 1")
                    .bind(me).bind(to).bind(req.offset_id).bind(-req.add_offset).fetch_optional(&mut *db).await?;
                boundary
                    .unwrap_or(i32::MAX)
                    .min(if req.max_id > 0 { req.max_id } else { i32::MAX })
            } else {
                upper
            };
            let rows = sqlx::query_as::<_, Message>(&format!(
                "{READ} AND i.peer=$2 AND i.pts<$3 AND i.pts>$4
                 AND ($5=0 OR i.sent_at<$5) ORDER BY i.pts DESC LIMIT $6"
            ))
            .bind(me)
            .bind(to)
            .bind(upper)
            .bind(req.min_id)
            .bind(req.offset_date)
            .bind(req.limit.min(100) as i64)
            .fetch_all(db)
            .await?;
            out.put(t::messages::Messages::CONSTRUCTOR_ID);
            out.messages(me, &rows, false);
        }
        f::updates::GetState::CONSTRUCTOR_ID => {
            let _: f::updates::GetState = parse(data)?;
            let pts: i32 = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(&mut *db)
                .await?;
            out.state(pts, unread_at(db, me, pts).await?);
        }
        f::updates::GetDifference::CONSTRUCTOR_ID => {
            let req: f::updates::GetDifference = parse(data)?;
            if req.pts < 0
                || req.qts != 0
                || req.pts_total_limit.is_some()
                || req.qts_limit.is_some()
            {
                return Err(Error::Bad);
            }
            let limit = req.pts_limit.unwrap_or(100).clamp(1, 100) as usize;
            // Freeze the upper cursor before reading either journal. All writers
            // advance the account counter atomically with the journal entries.
            let head: i32 = sqlx::query_scalar("SELECT pts FROM accounts WHERE id=$1")
                .bind(me)
                .fetch_one(&mut *db)
                .await?;
            if req.pts > head {
                return Err(Error::Rpc(400, "PERSISTENT_TIMESTAMP_INVALID"));
            }
            let end = head.min(req.pts.saturating_add(limit as i32));
            if head == req.pts {
                out.put(t::updates::DifferenceEmpty::CONSTRUCTOR_ID);
                out.put(now() as i32);
                out.put(0i32);
            } else {
                let rows: Vec<Message> =
                    sqlx::query_as(&format!("{READ} AND i.pts>$2 AND i.pts<=$3 ORDER BY i.pts"))
                        .bind(me)
                        .bind(req.pts)
                        .bind(end)
                        .fetch_all(&mut *db)
                        .await?;
                let receipts:Vec<Receipt>=sqlx::query_as(
                    "SELECT r.peer,a.display_name,r.pts,r.outgoing,r.through_id,
                     (SELECT count(*)::int FROM live_inbox i WHERE i.owner_id=$1 AND i.peer=r.peer AND i.sender<>$1 AND i.sender=r.peer AND i.pts>r.through_id AND i.pts<=r.pts) unread
                     FROM read_updates r JOIN accounts a ON r.peer=a.id WHERE r.owner_id=$1 AND r.pts>$2 AND r.pts<=$3 UNION ALL
                     SELECT -g.room,rm.title,g.pts,false,g.through_id,(SELECT count(*)::int FROM timeline WHERE owner_id=$1 AND peer=-g.room AND sender<>$1 AND pts>g.through_id AND pts<=g.pts)
                     FROM group_reads g JOIN rooms rm ON rm.id=g.room WHERE g.owner_id=$1 AND g.pts>$2 AND g.pts<=$3 ORDER BY 3")
                    .bind(me).bind(req.pts).bind(end).fetch_all(&mut *db).await?;
                let more = end < head;
                // Layer 233 removed the optional topics flag from Difference.
                if layer == 233 {
                    out.put(if more { 0xa8fb1981u32 } else { 0x00f49ca0u32 });
                } else {
                    out.put(if more {
                        t::updates::DifferenceSlice::CONSTRUCTOR_ID
                    } else {
                        t::updates::Difference::CONSTRUCTOR_ID
                    });
                    out.put(0i32);
                }
                let changes = changed(db, me, req.pts, end).await?;
                let deleted: Vec<(i32, i32)> = sqlx::query_as(
                    "SELECT pts,message_id FROM deletions WHERE owner_id=$1 AND pts>$2 AND pts<=$3",
                )
                .bind(me)
                .bind(req.pts)
                .bind(end)
                .fetch_all(&mut *db)
                .await?;
                out.page(me, &rows, &receipts, &changes, Page::Changes(&deleted));
                out.state(end, unread_at(db, me, end).await?);
            }
        }
        f::contacts::Search::CONSTRUCTOR_ID => {
            if word(data, 4)? != 0 {
                return Err(Error::Bad);
            }
            string_bound(data, 8)?;
            let req: f::contacts::Search = parse(data)?;
            if req.q.len() > 128 || req.q.contains('\0') || req.limit <= 0 {
                return Err(Error::Bad);
            }
            let users: Vec<(i64, String)> = sqlx::query_as(
                "SELECT id,display_name FROM accounts WHERE enabled AND directory_active AND id<1000000000000
                 AND issuer=(SELECT issuer FROM accounts WHERE id=$1)
                 AND (issuer<>'opx:community' OR lower(handle)=lower($2) OR EXISTS(SELECT 1 FROM personal_contacts WHERE owner_id=$1 AND contact=accounts.id))
                 AND id<>$1 AND strpos(lower(display_name||chr(10)||handle||chr(10)||work_email||chr(10)||department),lower($2))>0 ORDER BY lower(handle)=lower($2) DESC,id LIMIT $3",
            )
            .bind(me)
            .bind(req.q)
            .bind(req.limit.min(100) as i64)
            .fetch_all(db)
            .await?;
            out.put(t::contacts::Found::CONSTRUCTOR_ID);
            out.vector(0);
            out.vector(users.len());
            for (id, _) in &users {
                out.peer(*id)
            }
            out.vector(0);
            out.users(me, users.into_iter().collect());
        }
        f::auth::LogOut::CONSTRUCTOR_ID => {
            let _: f::auth::LogOut = parse(data)?;
            sqlx::query("DELETE FROM devices WHERE key_id=$1")
                .bind(kid)
                .execute(&mut *db)
                .await?;
            sqlx::query("INSERT INTO audit(account_id,action) VALUES($1,'logout')")
                .bind(me)
                .execute(db)
                .await?;
            out.put(t::auth::LoggedOut::CONSTRUCTOR_ID);
            out.put(0i32);
        }
        _ => return Err(Error::Rpc(400, "METHOD_INVALID")),
    }
    Ok(out.0)
}

pub async fn send(
    db: &mut PgConnection,
    me: i64,
    to: i64,
    random: i64,
    text: &str,
    file: Option<&str>,
    reply: Option<i32>,
) -> Result<(i32, i32)> {
    if text.trim().is_empty() || text.contains('\0') || text.chars().count() > 4096 {
        return Err(Error::Bad);
    }
    // Canonical locking also serializes simultaneous retries from different devices.
    let members: Vec<(i64,)> = sqlx::query_as(
        "SELECT id FROM accounts WHERE id IN ($1,$2) AND enabled AND directory_active AND issuer=(SELECT issuer FROM accounts WHERE id=$1) ORDER BY id FOR UPDATE",
    )
    .bind(me)
    .bind(to)
    .fetch_all(&mut *db)
    .await?;
    if members.len() != 1 + usize::from(to != me) {
        return Err(Error::Rpc(400, "PEER_ID_INVALID"));
    }
    let target: Option<(i64, i64)> = if let Some(id) = reply {
        Some(
            sqlx::query_as(
                "SELECT sender,random_id FROM live_inbox WHERE owner_id=$1 AND peer=$2 AND pts=$3",
            )
            .bind(me)
            .bind(to)
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Bad)?,
        )
    } else {
        None
    };
    type Previous = (
        i32,
        i32,
        i64,
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
    );
    let old: Option<Previous> = sqlx::query_as(
        "SELECT i.pts,m.sent_at,m.recipient,coalesce(m.original_body,m.body),m.file_id,m.reply_sender,m.reply_random FROM inbox i JOIN messages m USING(sender,random_id)
         WHERE i.owner_id=$1 AND i.sender=$1 AND i.random_id=$2",
    )
        .bind(me).bind(random).fetch_optional(&mut *db).await?;
    if let Some((pts, date, recipient, body, attachment, rs, rr)) = old {
        if target != rs.zip(rr) || to != recipient || text != body || attachment.as_deref() != file
        {
            return Err(Error::Rpc(400, "RANDOM_ID_DUPLICATE"));
        }
        return Ok((pts, date));
    }
    quota(db, me).await?;
    let date: i32 = sqlx::query_scalar(
        "INSERT INTO messages(sender,recipient,random_id,body,file_id,reply_sender,reply_random) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING sent_at",
    )
        .bind(me).bind(to).bind(random).bind(text).bind(file).bind(target.map(|t|t.0)).bind(target.map(|t|t.1)).fetch_one(&mut *db).await?;
    let pts: i32 = sqlx::query_scalar(
        "WITH advanced AS (
        UPDATE accounts SET pts=pts+1 WHERE id IN ($1,$2) RETURNING id,pts
    ), inserted AS (
        INSERT INTO inbox(owner_id,pts,peer,sender,random_id)
        SELECT id,pts,CASE WHEN id=$1 THEN $2 ELSE $1 END,$1,$3 FROM advanced RETURNING owner_id,pts
    ) SELECT pts FROM inserted WHERE owner_id=$1",
    )
    .bind(me)
    .bind(to)
    .bind(random)
    .fetch_one(&mut *db)
    .await?;
    if to >= crate::bots::FIRST {
        crate::bots::receive(db, to, me, random, false).await?;
    }
    Ok((pts, date))
}

pub async fn quota(db: &mut PgConnection, me: i64) -> Result<()> {
    let allowed = sqlx::query(
        "UPDATE accounts SET sends=CASE WHEN send_window=$2 THEN sends+1 ELSE 1 END,
             send_window=$2 WHERE id=$1 AND (send_window<>$2 OR sends<60)",
    )
    .bind(me)
    .bind(now() / 60)
    .execute(&mut *db)
    .await?;
    if allowed.rows_affected() == 0 {
        return Err(Error::Rpc(420, "FLOOD_WAIT_60"));
    }
    Ok(())
}
fn read_text(data: &[u8], off: usize) -> Result<(String, usize)> {
    string_bound(data, off)?;
    let value = String::from_bytes(&data[off..]).map_err(|_| Error::Bad)?;
    let end = off + value.to_bytes().len();
    if end > data.len() || value.contains('\0') {
        return Err(Error::Bad);
    }
    Ok((value, end))
}

async fn changed(db: &mut PgConnection, me: i64, after: i32, end: i32) -> Result<Vec<Message>> {
    Ok(sqlx::query_as("SELECT i.*,c.pts change_pts FROM timeline i
        JOIN (SELECT * FROM message_changes UNION ALL SELECT * FROM group_changes) c ON c.owner_id=i.owner_id AND c.message_id=i.pts
        WHERE i.owner_id=$1 AND c.pts>$2 AND c.pts<=$3 ORDER BY c.pts")
            .bind(me)
            .bind(after)
            .bind(end)
            .fetch_all(db)
            .await?,
    )
}

async fn mutate(db: &mut PgConnection, me: i64, data: &[u8]) -> Result<Vec<u8>> {
    let flags = word(data, 4)?;
    let end = 8 + peer_size(word(data, 8)?)?;
    let input = tl::enums::InputPeer::from_bytes(data.get(8..end).ok_or(Error::Bad)?)
        .map_err(|_| Error::Bad)?;
    let to = peer(input, me)?;
    let id = word(data, end)? as i32;
    let edit = word(data, 0)? == 0xb106e66c;
    let value = if edit {
        if flags & !0x802 != 0 || flags & 0x800 == 0 {
            return Err(Error::Bad);
        }
        let (s, len) = read_text(data, end + 4)?;
        if len != data.len() || s.trim().is_empty() || s.chars().count() > 4096 {
            return Err(Error::Bad);
        }
        Some(s)
    } else {
        if flags & !7 != 0 {
            return Err(Error::Bad);
        }
        if flags & 1 == 0 && data.len() == end + 4 {
            None
        } else if word(data, end + 4)? == 0x1cb5c415 {
            match word(data, end + 8)? {
                0 if data.len() == end + 12 => None,
                1 if word(data, end + 12)? == 0x1b2286b8 => {
                    let (s, len) = read_text(data, end + 16)?;
                    if len != data.len()
                        || s.trim().is_empty()
                        || s.len() > 32
                        || s.chars().any(char::is_control)
                    {
                        return Err(Error::Bad);
                    }
                    Some(s)
                }
                _ => return Err(Error::Bad),
            }
        } else {
            return Err(Error::Bad);
        }
    };
    let pts = if to < 0 {
        let room = -to;
        let (post,sender):(i32,i64)=sqlx::query_as("SELECT p.id,p.sender FROM posts p JOIN live_delivery g ON g.room=p.room AND g.post_id=p.id JOIN members b ON b.room=p.room AND b.member=g.owner_id WHERE g.owner_id=$1 AND g.pts=$2 AND p.room=$3 FOR UPDATE OF p")
            .bind(me).bind(id).bind(room).fetch_optional(&mut *db).await?.ok_or(Error::Bad)?;
        if edit && sender != me {
            return Err(Error::Rpc(403, "MESSAGE_AUTHOR_REQUIRED"));
        }
        let members:Vec<i64>=sqlx::query_scalar("SELECT a.id FROM accounts a JOIN members m ON m.member=a.id JOIN live_delivery g ON g.owner_id=a.id AND g.room=m.room WHERE m.room=$1 AND g.post_id=$2 AND a.enabled AND a.directory_active ORDER BY a.id FOR UPDATE OF a")
        .bind(room).bind(post).fetch_all(&mut *db).await?;
        if !members.contains(&me) {
            return Err(Error::Bad);
        }
        quota(db, me).await?;
        if edit {
            sqlx::query("UPDATE posts SET original_body=coalesce(original_body,body),body=$3,edited=$4 WHERE room=$1 AND id=$2")
                .bind(room).bind(post).bind(value).bind(now() as i32).execute(&mut *db).await?;
        } else if let Some(emoji) = value {
            sqlx::query("INSERT INTO group_reactions VALUES($1,$2,$3,$4) ON CONFLICT(room,post_id,actor) DO UPDATE SET emoji=excluded.emoji")
                .bind(room).bind(post).bind(me).bind(emoji).execute(&mut *db).await?;
        } else {
            sqlx::query("DELETE FROM group_reactions WHERE room=$1 AND post_id=$2 AND actor=$3")
                .bind(room)
                .bind(post)
                .bind(me)
                .execute(&mut *db)
                .await?;
        }
        sqlx::query_scalar("WITH advanced AS (UPDATE accounts SET pts=pts+1 WHERE id=ANY($1) RETURNING id,pts),
            written AS (INSERT INTO group_changes SELECT a.id,a.pts,g.pts FROM advanced a JOIN group_delivery g ON a.id=g.owner_id WHERE g.room=$2 AND g.post_id=$3 RETURNING owner_id,pts)
            SELECT pts FROM written WHERE owner_id=$4").bind(members).bind(room).bind(post).bind(me).fetch_one(&mut *db).await?
    } else {
        let members=sqlx::query("SELECT id FROM accounts WHERE id IN ($1,$2) AND enabled AND directory_active AND issuer=(SELECT issuer FROM accounts WHERE id=$1) ORDER BY id FOR UPDATE")
        .bind(me).bind(to).fetch_all(&mut *db).await?;
        if members.len() != 1 + usize::from(me != to) {
            return Err(Error::Bad);
        }
        let (sender, random): (i64, i64) = sqlx::query_as(
            "SELECT sender,random_id FROM live_inbox WHERE owner_id=$1 AND peer=$2 AND pts=$3",
        )
        .bind(me)
        .bind(to)
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Bad)?;
        if edit && sender != me {
            return Err(Error::Rpc(403, "MESSAGE_AUTHOR_REQUIRED"));
        }
        quota(db, me).await?;
        if edit {
            sqlx::query("UPDATE messages SET original_body=coalesce(original_body,body),body=$3,edited=$4 WHERE sender=$1 AND random_id=$2")
            .bind(sender).bind(random).bind(value).bind(now() as i32).execute(&mut *db).await?;
        } else if let Some(emoji) = value {
            sqlx::query("INSERT INTO reactions VALUES($1,$2,$3,$4) ON CONFLICT(sender,random_id,actor) DO UPDATE SET emoji=excluded.emoji")
            .bind(sender).bind(random).bind(me).bind(emoji).execute(&mut *db).await?;
        } else {
            sqlx::query("DELETE FROM reactions WHERE sender=$1 AND random_id=$2 AND actor=$3")
                .bind(sender)
                .bind(random)
                .bind(me)
                .execute(&mut *db)
                .await?;
        }
        if edit && to >= crate::bots::FIRST {
            crate::bots::receive(db, to, me, random, true).await?;
        }
        let pts:i32=sqlx::query_scalar("WITH advanced AS (UPDATE accounts SET pts=pts+1 WHERE id IN ($1,$2) RETURNING id,pts),
        written AS (INSERT INTO message_changes SELECT a.id,a.pts,i.pts FROM advanced a JOIN inbox i ON a.id=i.owner_id WHERE i.sender=$3 AND i.random_id=$4 RETURNING owner_id,pts)
        SELECT pts FROM written WHERE owner_id=$1").bind(me).bind(to).bind(sender).bind(random).fetch_one(&mut *db).await?;
        pts
    };
    let changes = changed(db, me, pts - 1, pts).await?;
    let row = changes.first().ok_or(Error::Busy)?;
    let mut out = Output::default();
    out.put(0x74ae4240u32);
    out.vector(1);
    out.update(me, row);
    out.users(
        me,
        [(
            if to < 0 { row.sender } else { to },
            row.display_name.clone(),
        )]
        .into_iter()
        .collect(),
    );
    out.vector(0);
    out.put(now() as i32);
    out.put(0i32);
    Ok(out.0)
}
/// Translate viewer-local IDs to each recipient's IDs before advancing their cursor.
/// Local deletion hides only this account's copy. Only authors may revoke globally.
async fn delete_messages(
    db: &mut PgConnection,
    me: i64,
    mut ids: Vec<i32>,
    revoke: bool,
) -> Result<(i32, i32)> {
    ids.sort_unstable();
    ids.dedup();
    let targets:Vec<(i64,i32,i64)>=sqlx::query_as("SELECT other.owner_id,other.pts,i.sender FROM inbox i JOIN inbox other USING(sender,random_id)
 WHERE i.owner_id=$1 AND i.pts=ANY($2) AND ($3 OR other.owner_id=$1)
 UNION ALL SELECT other.owner_id,other.pts,p.sender FROM group_delivery g JOIN members m ON m.room=g.room AND m.member=$1 JOIN posts p ON p.room=g.room AND p.id=g.post_id JOIN group_delivery other ON other.room=g.room AND other.post_id=g.post_id
 WHERE g.owner_id=$1 AND g.pts=ANY($2) AND ($3 OR other.owner_id=$1) ORDER BY 1,2")
 .bind(me).bind(ids).bind(revoke).fetch_all(&mut *db).await?;
    if revoke && targets.iter().any(|t| t.2 != me) {
        return Err(Error::Rpc(403, "MESSAGE_AUTHOR_REQUIRED"));
    }
    let owners: Vec<_> = targets.iter().map(|t| t.0).chain([me]).collect();
    let messages: Vec<_> = targets.iter().map(|t| t.1).collect();
    sqlx::query("SELECT id FROM accounts WHERE id=ANY($1) ORDER BY id FOR UPDATE")
        .bind(&owners)
        .execute(&mut *db)
        .await?;
    quota(db, me).await?;
    Ok(sqlx::query_as("WITH pending AS MATERIALIZED (
 SELECT x.owner_id,x.message_id,row_number() OVER(PARTITION BY owner_id ORDER BY message_id)::int n
 FROM unnest($1::bigint[],$2::integer[]) x(owner_id,message_id)
 WHERE message_id IS NOT NULL AND NOT EXISTS(SELECT FROM deletions d WHERE d.owner_id=x.owner_id AND d.message_id=x.message_id)
 ),counts AS (SELECT owner_id,max(n) amount FROM pending GROUP BY owner_id),
 advanced AS (UPDATE accounts a SET pts=pts+c.amount FROM counts c WHERE a.id=c.owner_id RETURNING a.id,a.pts,c.amount),
 written AS (INSERT INTO deletions SELECT owner_id,a.pts-a.amount+p.n,message_id FROM pending p JOIN advanced a ON a.id=p.owner_id)
 SELECT coalesce(u.pts,a.pts),coalesce(u.amount,0) FROM accounts a LEFT JOIN advanced u ON a.id=u.id WHERE a.id=$3")
 .bind(owners).bind(messages).bind(me).fetch_one(db).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layer_229_round_trip() {
        let mut out = Output::default();
        out.put(t::updates::Difference::CONSTRUCTOR_ID);
        out.put(0i32);
        out.messages(
            1,
            &[Message {
                pts: 1,
                peer: 2,
                sender: 2,
                recipient: 1,
                sent_at: 100,
                body: "first".into(),
                display_name: "Bob".into(),
                ..Default::default()
            }],
            true,
        );
        out.state(1, 1);
        let decoded = tl::enums::updates::Difference::from_bytes(&out.0).unwrap();
        assert_eq!(decoded.to_bytes(), out.0);
    }
    #[test]
    fn rejects_large_declared_strings() {
        assert!(string_bound(&[254, 255, 255, 255], 0).is_err());
        assert!(string_bound(&[1, 65, 0, 0], 0).is_ok());
        assert!(string_bound(&[], 0).is_err());
    }
}
