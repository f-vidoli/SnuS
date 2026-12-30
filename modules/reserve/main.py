"""Queue and time-slot reservations, ported from snus. Resources are listed in config.json."""
import json, threading
from datetime import datetime, timedelta
from html import escape
from pathlib import Path

from server import CALLER, Ask, Module

mod = Module("testing time? reserve")
RESOURCES = json.loads(Path(__file__).with_name("config.json").read_text())["resources"]
LOCK = threading.Lock()          # two people must not edit the reservations at once
FMT = "%Y-%m-%d %H:%M"
HELP = """reserve <path> [when <hours>] - join a queue or book a time
reserve show [mine] - reservations
reserve cancel - cancel one of yours
reserve subscribe|unsubscribe <namespace> - short names, e.g. faedo
reserve status - counts
reserve move <path> - advance a queue"""


# ---------- paths and resources ----------
def tokens(text):
    """"faedo.lavatrice destra" -> ["faedo", "lavatrice", "destra"]"""
    parts = (p.strip().lstrip("/").lower() for p in str(text).replace(".", " ").split())
    return [p for p in parts if p and p != "reserve"]


def node(path):
    current = RESOURCES
    for part in path:
        current = current.get(part) if isinstance(current, dict) else None
    return current


def kind_of(path):
    found = node(path)
    return found.get("type") if isinstance(found, dict) else None


def leaves(current=RESOURCES, prefix=()):
    if "type" in current:
        yield prefix
    else:
        for key, child in current.items():
            yield from leaves(child, (*prefix, key))


def resolve(words, namespaces):
    """Find the resource, either by full path or relative to an imported namespace."""
    if not words:
        raise ValueError("Usage: reserve <path> [when <hours>]")
    if kind_of(words):
        return words
    matches = {tuple(tokens(ns) + words) for ns in namespaces if kind_of(tokens(ns) + words)}
    name = ".".join(words)
    if len(matches) == 1:
        return list(matches.pop())
    if matches:
        raise ValueError(f"'{name}' is ambiguous: " + ", ".join(".".join(m) for m in matches))
    if node(words):
        raise ValueError(f"'{name}' is a namespace. Name the resource inside it.")
    raise ValueError(f"unknown resource '{name}'. Use the full path or reserve subscribe.")


# ---------- state ----------
def account():
    user = CALLER.get()
    if not user:
        raise ValueError("Log in first.")
    return user


def load():
    return mod.get("reserve.state") or {"queues": {}, "time_slots": {}}


def namespaces():
    return mod.get(f"reserve.namespaces.{account()['id']}", [])


def next_id(state):
    return 1 + max((r["id"] for group in state.values() for items in group.values() for r in items), default=0)


def describe(r):
    return f"{r['start']} {r['label']} ({r['hours']}h)" if r.get("start") else r["label"]


def mine(state, uid):
    """(group, path, position, reservation) for everything this user holds."""
    return [(group, path, i, r) for group in ("queues", "time_slots")
            for path, items in state[group].items()
            for i, r in enumerate(items, 1) if r["account"] == uid]


# ---------- commands ----------
@mod.command
def reserve(path: str, hours: int = 0):
    """Reserve a queue or time resource."""
    user = account()
    words = resolve(tokens(path), namespaces())
    name = ".".join(words)
    if kind_of(words) == "queue":
        if hours:
            raise ValueError("queue reservations do not take 'when <hours>'")
        with LOCK:
            state = load()
            queue = state["queues"].setdefault(name, [])
            queue.append({"id": next_id(state), "account": user["id"], "label": "@" + user["username"]})
            mod.set("reserve.state", state)
        return f"Reserved {name} (queue position {len(queue)})."
    hours = min(max(hours or node(words).get("slot_hours", 1), 1), 24 * 7)

    def ask_time(question):
        """Offer a quick time and cancel as inline options, plus a temporary Cancel button."""
        soon = (datetime.now().replace(minute=0, second=0, microsecond=0)
                + timedelta(hours=1)).strftime(FMT)
        return Ask(question, book, buttons=[["Cancel"]],
                   options=[("Next hour", soon), ("Cancel", "cancel")])

    def book(text):
        if text.strip().lower() in ("cancel", "stop"):
            return "Reservation canceled."
        try:
            start = datetime.strptime(text.strip().replace("T", " "), FMT)
        except ValueError:
            return ask_time("Invalid format. Use YYYY-MM-DD HH:MM, or 'cancel'.")
        end = start + timedelta(hours=hours)
        with LOCK:
            state = load()
            slots = state["time_slots"].setdefault(name, [])
            for r in slots:
                other = datetime.strptime(r["start"], FMT)
                if start < other + timedelta(hours=r["hours"]) and other < end:
                    return ask_time(f"{name} is already reserved then. Send another time, or 'cancel'.")
            slots.append({"id": next_id(state), "account": user["id"], "label": "@" + user["username"],
                          "start": start.strftime(FMT), "hours": hours})
            slots.sort(key=lambda r: r["start"])
            mod.set("reserve.state", state)
        return f"Reserved {name} at {start.strftime(FMT)} for {hours}h."

    return ask_time(f"Time reservation for {name} ({hours}h). Send the start as YYYY-MM-DD HH:MM, or 'cancel'.")


@mod.command
def show():
    """Show reservations in your namespaces."""
    spaces, state, lines = namespaces(), load(), ["Reservations:"]
    for group, label in (("queues", "queue"), ("time_slots", "time")):
        for path, items in state[group].items():
            if items and (not spaces or any(path == n or path.startswith(n + ".") for n in spaces)):
                lines.append(f"- {path} [{label}]")
                lines += [f"  {i}. {describe(r)}" for i, r in enumerate(items, 1)]
    if len(lines) == 1:
        lines.append("(none)")
    lines.append(f"Namespaces: {', '.join(spaces)}" if spaces else "Tip: reserve subscribe <namespace>")
    return "\n".join(lines)


@mod.command
def showmine():
    """Show reservations made by you."""
    found = mine(load(), account()["id"])
    lines = [f"- {path} [queue] position {i}" if group == "queues" else f"- {path} [time] {r['start']} ({r['hours']}h)"
             for group, path, i, r in found]
    return "\n".join(["My reservations:", *(lines or ["(none)"])])


@mod.command
def cancel():
    """Cancel one of your reservations."""
    uid = account()["id"]
    items = mine(load(), uid)
    if not items:
        return "No reservations to cancel."
    menu = "\n".join(f"{n}. {path} " + (f"[queue, position {i}]" if group == "queues" else f"[{r['start']}, {r['hours']}h]")
                     for n, (group, path, i, r) in enumerate(items, 1))

    def choose(text):
        text = text.strip().lower()
        if text in ("cancel", "stop"):
            return "Canceled."
        if not (text.isdecimal() and 1 <= int(text) <= len(items)):
            return Ask(f"Reply with a number 1-{len(items)} or 'cancel'.", choose,
                       buttons=[["Cancel"]], options=[("Cancel", "cancel")])
        group, path, _, chosen = items[int(text) - 1]
        with LOCK:
            state = load()
            before = state[group].get(path, [])
            after = [r for r in before if not (r["id"] == chosen["id"] and r["account"] == uid)]
            if len(after) == len(before):
                return "Reservation not found (maybe already removed)."
            state[group][path] = after
            mod.set("reserve.state", state)
        return f"Canceled {path}."

    options = [(f"{n}. {path}", str(n)) for n, (group, path, i, r) in enumerate(items, 1)]
    options.append(("Cancel", "cancel"))
    return Ask("Which one? Reply with its number, or 'cancel'.\n" + menu, choose,
               buttons=[["Cancel"]], options=options)


@mod.command
def subscribe(path: str):
    """Import a resource namespace, so you can use short names."""
    words = tokens(path)
    name = ".".join(words)
    if not words or node(words) is None:
        raise ValueError(f"unknown namespace '{name}'")
    spaces = sorted({*namespaces(), name})
    seen = {}
    for space in spaces:                       # one short name must not mean two resources
        base = tokens(space)
        for leaf in leaves():
            if list(leaf[:len(base)]) == base:
                for i in range(len(base), len(leaf)):
                    if seen.setdefault(leaf[i:], leaf) != leaf:
                        raise ValueError(f"ambiguous: '{'.'.join(leaf[i:])}' would mean two resources")
    mod.set(f"reserve.namespaces.{account()['id']}", spaces)
    return f"Imported '{name}'."


@mod.command
def unsubscribe(path: str):
    """Remove an imported namespace."""
    name, spaces = ".".join(tokens(path)), namespaces()
    if name not in spaces:
        raise ValueError(f"namespace '{name}' is not imported")
    mod.set(f"reserve.namespaces.{account()['id']}", [s for s in spaces if s != name])
    return f"Removed '{name}'."


@mod.command
def status():
    """Show reservation counts."""
    state = load()
    queues, times = (sum(map(len, state[g].values())) for g in ("queues", "time_slots"))
    return f"reserve status: {queues} queue reservations, {times} time reservations"


@mod.command
def move(path: str):
    """Advance a queue by one person. Other modules can call this too."""
    words = tokens(path)
    name = ".".join(words)
    if kind_of(words) != "queue":
        raise ValueError(f"'{name}' is not a queue")
    with LOCK:
        state = load()
        queue = state["queues"].get(name)
        if not queue:
            return f"Queue {name} is already empty."
        removed = queue.pop(0)
        mod.set("reserve.state", state)
    return f"Moved queue {name}: removed {describe(removed)}."


@mod.text
def typed(words):
    """Chat syntax: "reserve faedo lavatrice destra", "reserve aula when 2", "reserve show mine"."""
    if not words:
        return HELP
    first, rest = words[0].lower(), " ".join(words[1:])
    if first == "show":
        return showmine() if rest.lower() == "mine" else show()
    if first in ("showmine", "cancel", "status"):
        return {"showmine": showmine, "cancel": cancel, "status": status}[first]()
    if first in ("subscribe", "unsubscribe", "move"):
        return {"subscribe": subscribe, "unsubscribe": unsubscribe, "move": move}[first](rest)
    hours = 0
    if len(words) > 2 and words[-2].lower() == "when" and words[-1].isdecimal():
        words, hours = words[:-2], int(words[-1])
    return reserve(" ".join(words), hours)


def draw_widget(state):
    """Who is waiting and what is booked."""
    rows = [f"<li><b>{escape(path)}</b>: {escape(', '.join(describe(r) for r in items))}</li>"
            for group in ("queues", "time_slots") for path, items in state[group].items() if items]
    mod.widget("Reservations", f"<ul>{''.join(rows)}</ul>" if rows else "Everything is free.")


@mod.on_start
def first_widget():
    draw_widget(load())


@mod.on_variable("reserve.state")
def announce(name, state):
    draw_widget(load())                      # re-read, so a late trigger is never stale
    queues, times = (sum(map(len, state[g].values())) for g in ("queues", "time_slots"))
    mod.publish("Reserve updated", f"{queues} queue reservation(s), {times} time reservation(s)")
