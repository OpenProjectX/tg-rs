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
        self.put(t::PeerUser::CONSTRUCTOR_ID);
        self.put(id);
    }
    fn users(&mut self, me: i64, users: BTreeMap<i64, String>) {
        self.vector(users.len());
        for (id, name) in users {
            self.put(t::User::CONSTRUCTOR_ID);
            self.put(3 | if id == me { 1 << 10 } else { 0 });
            self.put(0i32);
            self.put(id);
            self.put(0i64); // All active employees are discoverable within one deployment.
            self.put(name);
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
            if difference {
                Page::Changes
            } else {
                Page::History
            },
        );
    }
    fn page(&mut self, me: i64, rows: &[Message], receipts: &[Receipt], page: Page) {
        self.vector(rows.len());
        let mut users = BTreeMap::new();
        for row in rows {
            self.put(t::Message::CONSTRUCTOR_ID);
            self.put(256 | if row.sender == me { 2 } else { 0 });
            self.put(0i32);
            self.put(row.pts);
            self.peer(row.sender);
            self.peer(row.recipient);
            self.put(row.sent_at);
            self.put(row.body.clone());
            users.insert(row.peer, row.display_name.clone());
        }
        match page {
            Page::History => self.vector(0),
            Page::Dialogs => {}
            Page::Changes => {
                self.vector(0);
                self.vector(receipts.len());
                for r in receipts {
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
                    users.insert(r.peer, r.display_name.clone());
                }
            }
        }
        self.vector(0); // chats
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
        _ => Err(Error::Bad),
    }
}
fn peer(p: tl::enums::InputPeer, me: i64) -> Result<i64> {
    match p {
        tl::enums::InputPeer::PeerSelf => Ok(me),
        tl::enums::InputPeer::User(u) if u.user_id > 0 && u.access_hash == 0 => Ok(u.user_id),
        _ => Err(Error::Rpc(400, "PEER_ID_INVALID")),
    }
}

enum Page {
    History,
    Dialogs,
    Changes,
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
#[derive(sqlx::FromRow)]
struct Message {
    pts: i32,
    peer: i64,
    sender: i64,
    recipient: i64,
    sent_at: i32,
    body: String,
    display_name: String,
}
const READ: &str = "SELECT i.pts,i.peer,m.sender,m.recipient,m.sent_at,m.body,a.display_name
 FROM inbox i JOIN messages m USING(sender,random_id) JOIN accounts a ON i.peer=a.id
 WHERE i.owner_id=$1";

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
 SELECT count(*)::integer FROM inbox i LEFT JOIN markers m USING(peer)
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
               "SELECT coalesce(r.through_id,0),
                 coalesce((SELECT i.pts FROM inbox i JOIN inbox other USING(sender,random_id)
                     WHERE other.owner_id=p.id AND other.pts=o.through_id AND i.owner_id=$1),0),
                 (SELECT count(*)::int FROM inbox i WHERE i.owner_id=$1 AND i.peer=p.id AND i.sender<>$1 AND i.sender=p.id AND i.pts>coalesce(r.through_id,0))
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
    out.page(me, rows, &[], Page::Dialogs);
    Ok(())
}

async fn empty_peer(out: &mut Output, db: &mut PgConnection, me: i64, id: i64) -> Result<()> {
    let name: String = sqlx::query_scalar(
        "SELECT display_name FROM accounts WHERE id=$2 AND enabled
        AND issuer=(SELECT issuer FROM accounts WHERE id=$1)",
    )
    .bind(me)
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Rpc(400, "PEER_ID_INVALID"))?;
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
    out.vector(0);
    out.users(me, [(id, name)].into_iter().collect());
    Ok(())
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
            let entries:Vec<(i64,String)>=sqlx::query_as("SELECT id,display_name FROM accounts
                  WHERE issuer=(SELECT issuer FROM accounts WHERE id=$1) AND enabled AND id<>$1 ORDER BY id LIMIT 1000")
                   .bind(me).fetch_all(db).await?;
            out.put(t::contacts::Contacts::CONSTRUCTOR_ID);
            out.vector(entries.len());
            for (id, _) in &entries {
                out.put(t::Contact::CONSTRUCTOR_ID);
                out.put(*id);
                out.put(true)
            }
            out.put(entries.len() as i32);
            out.users(me, entries.into_iter().collect());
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
            let through: Option<i32> = sqlx::query_scalar(
                "SELECT max(pts) FROM inbox WHERE owner_id=$1 AND peer=$2 AND ($3=0 OR pts<=$3)",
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
                    0x7f3b18ea | 0xdde8a54c | t::InputPeerSelf::CONSTRUCTOR_ID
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
                "{READ} AND i.pts=(SELECT max(pts) FROM inbox WHERE owner_id=$1 AND peer=i.peer)
                AND ($2=0 OR i.pts<$2) AND ($3=0 OR m.sent_at<=$3) ORDER BY i.pts DESC LIMIT $4"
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
        f::messages::SendMessage::CONSTRUCTOR_ID => {
            if word(data, 4)? & !0xe2 != 0 {
                return Err(Error::Bad);
            }
            string_bound(data, 8 + peer_size(word(data, 8)?)?)?;
            let req: f::messages::SendMessage = parse(data)?;
            let to = peer(req.peer, me)?;
            let (pts, date) = send(db, me, to, req.random_id, &req.message, None).await?;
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
            if req.add_offset != 0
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
            let rows = sqlx::query_as::<_, Message>(&format!(
                "{READ} AND i.peer=$2 AND i.pts<$3 AND i.pts>$4
                 AND ($5=0 OR m.sent_at<$5) ORDER BY i.pts DESC LIMIT $6"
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
                     (SELECT count(*)::int FROM inbox i WHERE i.owner_id=$1 AND i.peer=r.peer AND i.sender<>$1 AND i.sender=r.peer AND i.pts>r.through_id AND i.pts<=r.pts) unread
                     FROM read_updates r JOIN accounts a ON r.peer=a.id WHERE r.owner_id=$1 AND r.pts>$2 AND r.pts<=$3 ORDER BY r.pts")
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
                out.page(me, &rows, &receipts, Page::Changes);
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
                "SELECT id,display_name FROM accounts WHERE enabled
                 AND issuer=(SELECT issuer FROM accounts WHERE id=$1)
                 AND id<>$1 AND strpos(lower(display_name),lower($2))>0 ORDER BY id LIMIT $3",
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
) -> Result<(i32, i32)> {
    if text.trim().is_empty() || text.contains('\0') || text.chars().count() > 4096 {
        return Err(Error::Bad);
    }
    // Canonical locking also serializes simultaneous retries from different devices.
    let members: Vec<(i64,)> = sqlx::query_as(
        "SELECT id FROM accounts WHERE id IN ($1,$2) AND enabled AND issuer=(SELECT issuer FROM accounts WHERE id=$1) ORDER BY id FOR UPDATE",
    )
    .bind(me)
    .bind(to)
    .fetch_all(&mut *db)
    .await?;
    if members.len() != 1 + usize::from(to != me) {
        return Err(Error::Rpc(400, "PEER_ID_INVALID"));
    }
    let old: Option<(i32, i32, i64, String,Option<String>)> = sqlx::query_as(
        "SELECT i.pts,m.sent_at,m.recipient,m.body,m.file_id FROM inbox i JOIN messages m USING(sender,random_id)
         WHERE i.owner_id=$1 AND i.sender=$1 AND i.random_id=$2",
    )
        .bind(me).bind(random).fetch_optional(&mut *db).await?;
    if let Some((pts, date, recipient, body, attachment)) = old {
        if to != recipient || text != body || attachment.as_deref() != file {
            return Err(Error::Rpc(400, "RANDOM_ID_DUPLICATE"));
        }
        return Ok((pts, date));
    }
    quota(db, me).await?;
    let date: i32 = sqlx::query_scalar(
        "INSERT INTO messages(sender,recipient,random_id,body,file_id) VALUES($1,$2,$3,$4,$5) RETURNING sent_at",
    )
        .bind(me).bind(to).bind(random).bind(text).bind(file).fetch_one(&mut *db).await?;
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
    .fetch_one(db)
    .await?;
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
