"""TTL Smart Companion — Optional Python Bridge (TikTokLive >= 7.0.0).

Security contract:
- Reads target username, optional session cookie (`sessionid` or `sessionid|tt-target-idc`),
  and optional EulerStream API key EXCLUSIVELY from environment variables:
    * TTL_BRIDGE_USERNAME   (required)
    * TTL_BRIDGE_SESSION_ID (optional, plain sessionid or `sessionid|tt-target-idc`)
    * TTL_BRIDGE_API_KEY    (optional EulerStream API key)
- NEVER accepts secrets via CLI arguments and NEVER echoes secrets to stdout or stderr.
- Emits newline-delimited JSON (NDJSON) events on stdout for supervised Rust ingestion.
"""

from __future__ import annotations

import asyncio
from collections import deque
import json
import os
import sys
from typing import Any


def emit(payload: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=False) + "\n")
    sys.stdout.flush()


try:
    from TikTokLive import TikTokLiveClient
    from TikTokLive.client.web.web_settings import WebDefaults
    from TikTokLive.events import (
        CommentEvent,
        ConnectEvent,
        DisconnectEvent,
        FollowEvent,
        GiftEvent,
        LikeEvent,
        RoomUserSeqEvent,
    )
except ImportError as import_err:
    emit(
        {
            "type": "status",
            "connected": False,
            "code": "PYTHON_BRIDGE_MISSING_DEPS",
            "text": 'TikTokLive>=7.0.0 is not installed. Run: pip install "TikTokLive>=7.0.0"',
        }
    )
    sys.stderr.write(
        f"PYTHON_BRIDGE_MISSING_DEPS: {import_err}. "
        'Install with: pip install "TikTokLive>=7.0.0"\n'
    )
    sys.stderr.flush()
    sys.exit(2)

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


def _extract_user_fields(user: Any) -> tuple[str, str, str]:
    """Returns (unique_id, numeric_id, nickname) safely."""
    unique_id = str(getattr(user, "unique_id", "") or getattr(user, "display_id", "") or "").strip()
    raw_id = getattr(user, "id", None) or getattr(user, "user_id", None)
    numeric_id = str(raw_id).strip() if raw_id not in (None, 0, "") else ""
    if not unique_id:
        unique_id = numeric_id or "anon"
    nickname = str(getattr(user, "nickname", "") or unique_id).strip() or unique_id
    return unique_id, numeric_id, nickname


class Bridge:
    def __init__(self, username: str, session_id: str = "", api_key: str = "") -> None:
        self.username = username.lstrip("@").strip()
        self.session_id = session_id.strip()
        self.api_key = api_key.strip()
        self.seen_ids: deque[Any] = deque(maxlen=600)
        self.seen_set: set[Any] = set()

    def is_dup(self, msg_id: Any) -> bool:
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

    async def run_forever(self) -> None:
        if self.api_key:
            WebDefaults.tiktok_sign_api_key = self.api_key

        while True:
            emit(
                {
                    "type": "status",
                    "connected": False,
                    "text": f"Connecting to @{self.username}...",
                }
            )
            try:
                client = TikTokLiveClient(unique_id=self.username)
                if self.session_id:
                    if "|" in self.session_id:
                        sid, idc = [x.strip() for x in self.session_id.split("|", 1)]
                        if sid:
                            client.web.set_session(sid, idc or None)
                    else:
                        client.web.set_session(self.session_id, None)

                @client.on(ConnectEvent)
                async def on_connect(event: ConnectEvent) -> None:
                    room_id_val = getattr(event, "room_id", None) or getattr(client, "room_id", None)
                    room_id_str = str(room_id_val) if room_id_val else ""
                    payload: dict[str, Any] = {
                        "type": "status",
                        "connected": True,
                        "text": f"Connected to @{self.username}",
                    }
                    if room_id_str:
                        payload["room_id"] = room_id_str
                    emit(payload)

                    try:
                        def extract_fc(info_obj: Any) -> int:
                            if not info_obj:
                                return 0
                            owner = (
                                info_obj.get("owner")
                                if isinstance(info_obj, dict)
                                else getattr(info_obj, "owner", None)
                            )
                            if not owner:
                                return 0
                            fi = (
                                (owner.get("follow_info") or owner.get("followInfo"))
                                if isinstance(owner, dict)
                                else (
                                    getattr(owner, "follow_info", None)
                                    or getattr(owner, "followInfo", None)
                                )
                            )
                            if not fi:
                                return 0
                            val = (
                                (fi.get("follower_count") or fi.get("followerCount"))
                                if isinstance(fi, dict)
                                else (
                                    getattr(fi, "follower_count", None)
                                    or getattr(fi, "followerCount", None)
                                )
                            )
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
                async def on_disconnect(_: DisconnectEvent) -> None:
                    emit(
                        {
                            "type": "status",
                            "connected": False,
                            "text": "Disconnected, reconnecting...",
                        }
                    )

                @client.on(CommentEvent)
                async def on_comment(event: CommentEvent) -> None:
                    msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                    if self.is_dup(msg_id):
                        return
                    text = (getattr(event, "comment", "") or getattr(event, "content", "")).strip()
                    uid, numeric_id, nick = _extract_user_fields(getattr(event, "user", None))
                    if text:
                        emit(
                            {
                                "type": "comment",
                                "user_id": uid,
                                "numeric_id": numeric_id,
                                "nickname": nick,
                                "text": text,
                                "msg_id": str(msg_id or ""),
                            }
                        )

                @client.on(GiftEvent)
                async def on_gift(event: GiftEvent) -> None:
                    if getattr(event, "streaking", False):
                        return
                    msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                    if self.is_dup(msg_id):
                        return
                    uid, numeric_id, nick = _extract_user_fields(getattr(event, "user", None))
                    gift = getattr(event, "gift", None)
                    gift_name = str(getattr(gift, "name", "Gift") or "Gift")
                    gift_id = str(getattr(gift, "id", "") or getattr(event, "gift_id", "") or "")
                    coins = int(getattr(gift, "diamond_count", 1) or 1)
                    repeat_count = int(getattr(event, "repeat_count", 1) or 1)
                    emit(
                        {
                            "type": "gift",
                            "user_id": uid,
                            "numeric_id": numeric_id,
                            "nickname": nick,
                            "gift": gift_name,
                            "gift_id": gift_id,
                            "coins": coins,
                            "repeat_count": repeat_count,
                            "repeat_end": True,
                            "msg_id": str(msg_id or ""),
                        }
                    )

                @client.on(FollowEvent)
                async def on_follow(event: FollowEvent) -> None:
                    msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                    if self.is_dup(msg_id):
                        return
                    uid, numeric_id, nick = _extract_user_fields(getattr(event, "user", None))
                    emit(
                        {
                            "type": "follow",
                            "user_id": uid,
                            "numeric_id": numeric_id,
                            "nickname": nick,
                            "msg_id": str(msg_id or ""),
                        }
                    )

                if SubEvent is not None:

                    @client.on(SubEvent)
                    async def on_sub(event: Any) -> None:
                        msg_id = getattr(getattr(event, "common", None), "msg_id", None)
                        if self.is_dup(msg_id):
                            return
                        uid, numeric_id, nick = _extract_user_fields(getattr(event, "user", None))
                        emit(
                            {
                                "type": "subscribe",
                                "user_id": uid,
                                "numeric_id": numeric_id,
                                "nickname": nick,
                                "msg_id": str(msg_id or ""),
                            }
                        )

                @client.on(LikeEvent)
                async def on_like(event: LikeEvent) -> None:
                    count = int(getattr(event, "count", 1) or 1)
                    total = int(getattr(event, "total", 0) or 0)
                    uid, numeric_id, nick = _extract_user_fields(getattr(event, "user", None))
                    emit(
                        {
                            "type": "like",
                            "count": count,
                            "total": total,
                            "user_id": uid,
                            "numeric_id": numeric_id,
                            "nickname": nick,
                        }
                    )

                if JoinEvent is not None:

                    @client.on(JoinEvent)
                    async def on_join(event: Any) -> None:
                        uid, numeric_id, nick = _extract_user_fields(getattr(event, "user", None))
                        if uid and uid != "anon":
                            emit(
                                {
                                    "type": "join",
                                    "user_id": uid,
                                    "numeric_id": numeric_id,
                                    "nickname": nick,
                                }
                            )

                @client.on(RoomUserSeqEvent)
                async def on_viewers(event: RoomUserSeqEvent) -> None:
                    total = int(getattr(event, "m_total", 0) or getattr(event, "total", 0) or 0)
                    if total >= 0:
                        emit({"type": "viewers", "count": total})
                    try:
                        raw_ranks = (
                            getattr(event, "ranks", None)
                            or getattr(event, "ranks_list", None)
                            or []
                        )
                        top = []
                        for r in list(raw_ranks)[:5]:
                            u = getattr(r, "user", None)
                            uid, numeric_id, nick = _extract_user_fields(u)
                            score = int(
                                getattr(r, "score", 0)
                                or getattr(r, "fan_ticket_count", 0)
                                or 0
                            )
                            if nick:
                                top.append(
                                    {
                                        "user_id": uid or nick,
                                        "numeric_id": numeric_id,
                                        "nickname": nick,
                                        "coins": score,
                                    }
                                )
                        if top:
                            emit({"type": "room_ranks", "ranks": top})
                    except Exception:
                        pass

                await client.connect(process_connect_events=False, fetch_room_info=True)
            except Exception as err:
                err_name = type(err).__name__
                err_msg = str(err).replace("\n", " ")[:180]
                emit(
                    {
                        "type": "status",
                        "connected": False,
                        "text": f"{err_name}: {err_msg}",
                    }
                )
                sys.stderr.write(f"Bridge error ({err_name}): {err_msg}\n")
                sys.stderr.flush()

            await asyncio.sleep(4)


def main() -> None:
    username = os.environ.get("TTL_BRIDGE_USERNAME", "").strip()
    if not username:
        sys.stderr.write("TTL_BRIDGE_USERNAME environment variable is required.\n")
        sys.stderr.flush()
        sys.exit(1)

    session_id = os.environ.get("TTL_BRIDGE_SESSION_ID", "")
    api_key = os.environ.get("TTL_BRIDGE_API_KEY", "")

    bridge = Bridge(username=username, session_id=session_id, api_key=api_key)
    try:
        asyncio.run(bridge.run_forever())
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
