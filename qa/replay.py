"""Deterministic session and peer mocks for the synthetic scenario catalogue."""

from hashlib import sha256
from heapq import heappop, heappush
from itertools import count


ROOMS = {"lobby": True, "voice": True, "locked": True, "hidden": False}
LIMIT_MS = 3_600_000


def integer(value, minimum, maximum):
    return type(value) is int and minimum <= value <= maximum


def milliseconds(value):
    return integer(value, 0, LIMIT_MS)


def marker(value):
    return integer(value, 0, 255)


def size(value):
    return integer(value, 1, 256)


def boolean(value):
    return type(value) is bool


def voice_schedule(value):
    if type(value) is not dict or value.keys() != {
        "drop_marker_indices", "delay_ms_by_marker_index", "reorder_pair",
    }:
        raise ValueError
    drops, delays, pair = (value[key] for key in (
        "drop_marker_indices", "delay_ms_by_marker_index", "reorder_pair",
    ))
    if (type(drops) is not list or not drops or not all(map(marker, drops))
            or drops != sorted(set(drops))
            or type(pair) is not list or len(pair) != 2 or not all(map(marker, pair))
            or pair[0] >= pair[1] or type(delays) is not dict or not delays):
        raise ValueError
    delayed = {}
    for key, delay in delays.items():
        index = int(key)
        if str(index) != key or not marker(index) or not integer(delay, 1, LIMIT_MS):
            raise ValueError
        delayed[index] = delay
    if set(drops).intersection(delayed.keys() | set(pair)):
        raise ValueError
    return set(drops), delayed, tuple(pair)


class Clock:
    def __init__(self):
        self.now = 0
        self.pending = []
        self.order = count()

    def schedule(self, at, callback, *args):
        if not self.now <= at <= LIMIT_MS:
            raise ValueError
        heappush(self.pending, (at, next(self.order), callback, args))

    def later(self, delay, callback, *args):
        self.schedule(self.now + delay, callback, *args)

    def dispatch_through(self, cutoff):
        while self.pending and self.pending[0][0] <= cutoff:
            self.now, _, callback, args = heappop(self.pending)
            callback(*args)


class MockSession:
    def __init__(self, profile, faults=None):
        self.clock = Clock()
        self.connection = "closed"
        self.epoch = 0
        self.restored_ms = self.ready_ms = None
        self.occupied_slots = 0
        self.room = "none"
        self.group = self.initial_group = None
        self.result = "ok"
        self.focused = True
        self.mic_allowed = self.ptt_held = False
        self.chat_attempts = 0
        self.chat_pending = set()
        self.chat_result = None
        self.channel_receipts = set()
        self.out_of_scope_receipts = set()
        self.voice_frames = 0
        self.voice_arrivals = []
        self.faults = faults
        self.transfer = "aborted"
        self.file_source = b""
        self.file_buffer = bytearray()
        self.file_matches = False
        self.media_supported = profile == "ts6"
        self.watch = "off"
        self.decoded_frames = 0
        self.share = "off"
        self.capture_available = True
        self.picker_pending = False
        self.picker_opens = self.share_frames = self.peer_share_markers = 0

    def connect(self, setup_delay, group, room):
        if self.connection not in ("closed", "reconnecting"):
            raise ValueError
        self.restored_ms = self.clock.now if self.connection == "reconnecting" else None
        self.ready_ms = None
        self.epoch += 1
        self.connection = "connecting"
        self.occupied_slots += 1
        self.clock.later(setup_delay, self.setup_reply, self.epoch, group, room)

    def setup_reply(self, epoch, group, room):
        if self.connection == "connecting" and epoch == self.epoch:
            self.connection = "ready"
            if self.restored_ms is not None:
                self.ready_ms = self.clock.now
            self.room = room
            self.group = group
            if self.initial_group is None:
                self.initial_group = group
            self.result = "ok"

    def reset_link(self, connection):
        self.connection = connection
        self.room = "none"
        self.occupied_slots = 0
        self.ptt_held = False
        self.watch = "off"
        self.stop_share()

    def close(self):
        self.reset_link("closed")

    def link_lost(self):
        self.reset_link("reconnecting")
        self.result = "link_lost"

    def move(self, room, reply_delay):
        # The mock identity lacks access to the locked room.
        self.clock.later(reply_delay, self.move_reply, self.epoch, room, room != "locked")

    def move_reply(self, epoch, room, allowed):
        if self.connection == "ready" and epoch == self.epoch:
            self.result = "ok" if allowed else "denied"
            if allowed:
                self.room = room
                self.ptt_held = False

    def send_chat(self, room, timeout, ack_delay):
        if self.connection != "ready":
            raise ValueError
        self.chat_attempts += 1
        marker_id = self.chat_attempts
        self.chat_pending.add(marker_id)
        self.chat_result = None
        self.clock.later(1, self.chat_delivery, marker_id, room)
        if ack_delay is not None:
            self.clock.later(ack_delay, self.finish_chat, marker_id, "ok")
        self.clock.later(timeout, self.finish_chat, marker_id, "uncertain")

    def chat_delivery(self, marker_id, room):
        # The channel peer is in voice and the out-of-scope peer is in lobby.
        if room == "voice":
            self.channel_receipts.add(marker_id)
        elif room == "lobby":
            self.out_of_scope_receipts.add(marker_id)

    def finish_chat(self, marker_id, result):
        if marker_id in self.chat_pending:
            self.chat_pending.remove(marker_id)
            self.chat_result = result

    @property
    def mic_open(self):
        return (self.connection == "ready" and self.room == "voice"
                and self.mic_allowed and self.focused and self.ptt_held)

    def mic_permission(self, allowed):
        self.mic_allowed = allowed
        if not allowed:
            self.ptt_held = False

    def ptt(self, pressed):
        self.ptt_held = pressed and self.mic_allowed and self.focused
        if pressed:
            self.result = "ok" if self.mic_open else "denied"

    def focus(self, focused):
        self.focused = focused
        if not focused:
            self.ptt_held = False
            self.stop_share()

    def voice_burst(self, first, amount):
        if first + amount > 256:
            raise ValueError
        if not self.mic_open:
            return
        markers = list(range(first, first + amount))
        self.voice_frames += len(markers)
        drops, delays = set(), {}
        if self.faults is not None:
            drops, delays, (a, b) = self.faults
            if not drops.union(delays, (a, b)).issubset(markers):
                raise ValueError
            markers[a - first], markers[b - first] = markers[b - first], markers[a - first]
            self.faults = None
        for offset, marker_id in enumerate(markers):
            if marker_id not in drops:
                self.clock.later(offset + delays.get(marker_id, 0), self.receive_voice, marker_id)

    def receive_voice(self, marker_id):
        self.voice_arrivals.append((self.clock.now, marker_id))

    def file_start(self, length):
        if self.connection != "ready":
            raise ValueError
        self.transfer = "running"
        self.file_source = bytes(range(length))
        self.file_buffer.clear()
        self.file_matches = False

    def file_chunk(self, offset, length):
        if (self.transfer != "running" or offset + length > len(self.file_source)
                or len(self.file_buffer) + length > len(self.file_source)):
            raise ValueError
        self.file_buffer.extend(self.file_source[offset:offset + length])
        if len(self.file_buffer) == len(self.file_source):
            self.file_matches = sha256(self.file_buffer).digest() == sha256(self.file_source).digest()
            self.file_buffer.clear()
            self.transfer = "complete"

    def file_abort(self):
        self.file_buffer.clear()
        self.file_matches = False
        self.transfer = "aborted"

    def announce(self):
        if self.media_supported and self.connection == "ready":
            self.watch = "available"

    def watch_open(self):
        if self.watch == "available":
            self.watch = "viewing"

    def watch_frame(self):
        if self.watch == "viewing":
            self.decoded_frames += 1

    def source_left(self):
        self.watch = "off"

    def share_open(self):
        if not self.media_supported:
            self.result = "unsupported"
        elif self.connection == "ready" and self.focused and self.capture_available:
            self.picker_opens += 1
            self.picker_pending = True

    def picker_reply(self, consent):
        if self.picker_pending:
            self.picker_pending = False
            if consent:
                self.share = "live"

    def stop_share(self):
        self.picker_pending = False
        self.share = "off"

    def capture_route(self, available):
        self.capture_available = available
        if not available:
            self.stop_share()

    def queue_share_frame(self, delay):
        self.clock.later(delay, self.submit_share_frame)

    def submit_share_frame(self):
        if self.share == "live":
            self.share_frames += 1
            self.clock.later(1, self.receive_share_frame)

    def receive_share_frame(self):
        self.peer_share_markers += 1

    def snapshot(self, fields):
        values = {
            "connection": self.connection, "epoch": self.epoch, "room": self.room,
            "occupied_slots": self.occupied_slots,
            "visible_rooms": sum(ROOMS.values()) if self.connection == "ready" else 0,
            "group_preserved": self.group is not None and self.group == self.initial_group,
            "mic": "open" if self.mic_open else "closed",
            "result": self.chat_result or self.result,
            "chat_attempts": self.chat_attempts, "channel_receipts": len(self.channel_receipts),
            "out_of_scope_receipts": len(self.out_of_scope_receipts),
            "voice_frames": self.voice_frames, "peer_voice_markers": len(self.voice_arrivals),
            "transfer": self.transfer, "partial_bytes": len(self.file_buffer),
            "file_matches": self.file_matches,
            "watch": self.watch, "decoded_frames": self.decoded_frames, "share": self.share,
            "picker_opens": self.picker_opens, "share_frames": self.share_frames,
            "peer_share_markers": self.peer_share_markers,
        }
        if type(fields) is not list or not fields or len(set(fields)) != len(fields):
            raise ValueError
        return {field: values[field] for field in fields}


def room(value):
    return type(value) is str and ROOMS.get(value, False)


# Each fixture event is [offset_ms, command, ...arguments]. Only this table can
# select callbacks from fixture data.
COMMANDS = {
    "connect": (milliseconds, lambda value: value in ("member", "guest"), room),
    "close": (),
    "link_lost": (),
    "move": (room, milliseconds),
    "move_reply": (marker, room, boolean),
    "send_chat": (room, milliseconds, lambda value: value is None or milliseconds(value)),
    "chat_delivery": (marker, room),
    "mic_permission": (boolean,),
    "ptt": (boolean,),
    "focus": (boolean,),
    "voice_burst": (marker, size),
    "file_start": (size,),
    "file_chunk": (marker, size),
    "file_abort": (),
    "announce": (),
    "watch_open": (),
    "watch_frame": (),
    "source_left": (),
    "share_open": (),
    "picker_reply": (boolean,),
    "capture_route": (boolean,),
    "queue_share_frame": (milliseconds,),
}


def run_case(plan, profile):
    case_id = plan["case"]
    fields = {"case", "profiles", "steps"}
    if case_id == "voice":
        fields.add("network_faults")
    if plan.keys() != fields:
        raise ValueError
    faults = voice_schedule(plan["network_faults"]) if case_id == "voice" else None
    session = MockSession(profile, faults)
    observations = []
    previous_cutoff = -1
    for step in plan["steps"]:
        if step.keys() - {"expect"} != {"step", "at_ms", "deadline_ms", "stimulus", "settle_ms", "observe"}:
            raise ValueError
        at, settle, events = step["at_ms"], step["settle_ms"], step["stimulus"]
        if (not milliseconds(settle) or not previous_cutoff < at <= at + settle <= LIMIT_MS
                or type(events) is not list or not events):
            raise ValueError
        cutoff = at + settle
        for event in events:
            if type(event) is not list or len(event) < 2:
                raise ValueError
            offset, command, *args = event
            validators = COMMANDS[command]
            if (not milliseconds(offset) or offset > settle or len(args) != len(validators)
                    or not all(validate(arg) for validate, arg in zip(validators, args))):
                raise ValueError
            session.clock.schedule(at + offset, getattr(session, command), *args)
        session.clock.dispatch_through(cutoff)
        observations.append({
            "step": step["step"], "observed_ms": session.clock.now,
            "snapshot": session.snapshot(step["observe"]),
        })
        if case_id == "session" and step["step"] == "recovered":
            observations[-1].update(restored_ms=session.restored_ms, ready_ms=session.ready_ms)
        previous_cutoff = cutoff
    if session.clock.pending or session.faults is not None:
        raise ValueError
    return {"case": case_id, "observations": observations}
