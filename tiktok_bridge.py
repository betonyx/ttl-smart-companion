import asyncio
from collections import deque
import json
import sys
import time

from TikTokLive import TikTokLiveClient
from TikTokLive.events import (
    CommentEvent,
    ConnectEvent,
    DisconnectEvent,
    FollowEvent,
    GiftEvent,
    LikeEvent,
    RoomUserSeqEvent,
)
try:
    from TikTokLive.events import JoinEvent
except ImportError:
    JoinEvent = None
try:
    from TikTokLive.events import SubscribeEvent as SubEvent
except ImportError:
    try:
        from TikTokLive.events import SubNotifyEvent as SubEvent
    except ImportError:
        SubEvent = None


def emit(payload):
    sys.stdout.write(json.dumps(payload, ensure_ascii=False) + "\n")
    sys.stdout.flush()


class Bridge:
    def __init__(self, username, session_id=""):
        self.username = username.lstrip("@").strip()
        self.session_id = session_id.strip()
        self.seen_ids = deque(maxlen=600)
        self.seen_set = set()
        self.last_total_likes = 0

    def is_dup(self, msg_id):
        if not msg_id:
            return False
        if msg_id in self.seen_set:
            return True
        if len(self.seen_ids) == self.seen_ids.maxlen:
            oldest = self.seen_ids.popleft()
            self.seen_set.discard(oldest)
        self.seen_ids.append(msg_id)
        self.seen_set.add(msg_id)
        return False

    async def run_forever(self):
        while True:
            emit({"type": "status", "connected": False, "text": f"Connecting to @{self.username}..."})
            try:
                client = TikTokLiveClient(unique_id=self.username)
                if self.session_id:
                    if "|" in self.session_id:
                        sid, idc = [x.strip() for x in self.session_id.split("|", 1)]
                        if sid and idc:
                            client.web.set_session(sid, idc)

                @client.on(ConnectEvent)
                async def on_connect(_):
                    emit({"type": "status", "connected": True, "text": f"Connected to @{self.username}"})
                    try:
                        def extract_fc(info_obj):
                            if not info_obj:
                                return 0
                            owner = info_obj.get("owner") if isinstance(info_obj, dict) else getattr(info_obj, "owner", None)
                            if not owner:
                                return 0
                            fi = (owner.get("follow_info") or owner.get("followInfo")) if isinstance(owner, dict) else (getattr(owner, "follow_info", None) or getattr(owner, "followInfo", None))
                            if not fi:
                                return 0
                            val = (fi.get("follower_count") or fi.get("followerCount")) if isinstance(fi, dict) else (getattr(fi, "follower_count", None) or getattr(fi, "followerCount", None))
                            return int(val or 0)

                        fc = extract_fc(getattr(client, "room_info", None))
                        if fc <= 0 and hasattr(client, "web") and hasattr(client.web, "fetch_room_info"):
                            try:
                                fetched = await client.web.fetch_room_info()
                                fc = extract_fc(fetched)
                            except Exception:
                                pass
                        if fc > 0:
                            emit({"type": "streamer_info", "follower_count": fc})
                    except Exception:
                        pass

                @client.on(DisconnectEvent)
                async def on_disconnect(_):
                    emit({"type": "status", "connected": False, "text": "Disconnected, reconnecting..."})

                @client.on(CommentEvent)
                async def on_comment(event: CommentEvent):
                    msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                    if self.is_dup(msg_id):
                        return
                    text = (getattr(event, "comment", "") or getattr(event, "content", "")).strip()
                    user = getattr(event, "user", None)
                    uid = str(getattr(user, "unique_id", "anon") or "anon")
                    nick = str(getattr(user, "nickname", uid) or uid)
                    if text:
                        emit({"type": "comment", "user_id": uid, "nickname": nick, "text": text})

                @client.on(GiftEvent)
                async def on_gift(event: GiftEvent):
                    if getattr(event, "streaking", False):
                        return
                    msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                    if self.is_dup(msg_id):
                        return
                    user = getattr(event, "user", None)
                    uid = str(getattr(user, "unique_id", "anon") or "anon")
                    nick = str(getattr(user, "nickname", uid) or uid)
                    gift = getattr(event, "gift", None)
                    gift_name = str(getattr(gift, "name", "Gift") or "Gift")
                    coins = int(getattr(gift, "diamond_count", 1) or 1)
                    repeat_count = int(getattr(event, "repeat_count", 1) or 1)
                    emit({
                        "type": "gift",
                        "user_id": uid,
                        "nickname": nick,
                        "gift": gift_name,
                        "coins": coins,
                        "repeat_count": repeat_count,
                    })

                @client.on(FollowEvent)
                async def on_follow(event: FollowEvent):
                    msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                    if self.is_dup(msg_id):
                        return
                    user = getattr(event, "user", None)
                    uid = str(getattr(user, "unique_id", "anon") or "anon")
                    nick = str(getattr(user, "nickname", uid) or uid)
                    emit({"type": "follow", "user_id": uid, "nickname": nick})

                if SubEvent is not None:
                    @client.on(SubEvent)
                    async def on_sub(event):
                        msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                        if self.is_dup(msg_id):
                            return
                        user = getattr(event, "user", None)
                        uid = str(getattr(user, "unique_id", "anon") or "anon")
                        nick = str(getattr(user, "nickname", uid) or uid)
                        emit({"type": "subscribe", "user_id": uid, "nickname": nick})

                @client.on(LikeEvent)
                async def on_like(event: LikeEvent):
                    count = int(getattr(event, "count", 1) or 1)
                    total = int(getattr(event, "total", 0) or 0)
                    user = getattr(event, "user", None)
                    uid = str(getattr(user, "unique_id", "") or "")
                    nick = str(getattr(user, "nickname", uid) or uid)
                    emit({"type": "like", "count": count, "total": total, "user_id": uid, "nickname": nick})

                if JoinEvent is not None:
                    @client.on(JoinEvent)
                    async def on_join(event):
                        user = getattr(event, "user", None)
                        uid = str(getattr(user, "unique_id", "") or "")
                        nick = str(getattr(user, "nickname", uid) or uid)
                        if uid:
                            emit({"type": "join", "user_id": uid, "nickname": nick})

                @client.on(RoomUserSeqEvent)
                async def on_viewers(event: RoomUserSeqEvent):
                    total = int(getattr(event, "m_total", 0) or getattr(event, "total", 0) or 0)
                    if total >= 0:
                        emit({"type": "viewers", "count": total})
                    try:
                        raw_ranks = getattr(event, "ranks", None) or getattr(event, "ranks_list", None) or []
                        top = []
                        for r in list(raw_ranks)[:3]:
                            u = getattr(r, "user", None)
                            uid = str(getattr(u, "unique_id", "") or "")
                            nick = str(getattr(u, "nickname", uid) or uid)
                            score = int(getattr(r, "score", 0) or getattr(r, "fan_ticket_count", 0) or 0)
                            if nick:
                                top.append({"user_id": uid or nick, "nickname": nick, "coins": score})
                        if top:
                            emit({"type": "room_ranks", "ranks": top})
                    except Exception:
                        pass

                await client.connect(process_connect_events=False, fetch_room_info=True)
            except Exception as e:
                emit({"type": "status", "connected": False, "text": f"Error: {str(e)[:80]}"})

            await asyncio.sleep(4)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(1)
    uname = sys.argv[1]
    sid = sys.argv[2] if len(sys.argv) > 2 else ""
    bridge = Bridge(uname, sid)
    try:
        asyncio.run(bridge.run_forever())
    except KeyboardInterrupt:
        pass
