"""SnuS in Python: a small server whose features live in modules/.  Run: python server.py"""
import asyncio, contextvars, importlib.util, inspect, json, logging, os, re, secrets, shutil
import sqlite3, sys, tarfile, tempfile, threading, time, urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from flask import Flask, abort, jsonify, request, session
from werkzeug.security import check_password_hash, generate_password_hash

ROOT = Path(__file__).parent
DATA = ROOT / "data"
DATA.mkdir(exist_ok=True)
log = logging.getLogger("snus")
MODULES = {}
WIDGETS = {}                # module name -> {"title", "html"}, shown on the home page
TIMEOUT = 20
PUBLISH_HOOKS = []          # called with (module, title, body, format)
LINK_CODES = {}             # code -> (user_id, expires)
BOT = {"username": None}
_depth = contextvars.ContextVar("depth", default=0)
CALLER = contextvars.ContextVar("caller", default=None)   # user row of whoever is running a command
WAITING = {}                # (user_id, module) -> function waiting for that user's reply on the site


# A new connection per call keeps SQLite safe to use from any thread.
def db(sql, *args):
    con = sqlite3.connect(DATA / "snus.sqlite")
    con.row_factory = sqlite3.Row
    try:
        with con:
            return [dict(r) for r in con.execute(sql, args).fetchall()]
    finally:
        con.close()


# Tables are created on first start. variables holds shared state; links ties chats to users.
for table in (
    "users(id INTEGER PRIMARY KEY, username TEXT UNIQUE, password TEXT, admin INT)",
    "variables(name TEXT PRIMARY KEY, value TEXT)",
    "links(chat_id INTEGER PRIMARY KEY, user_id INT)",
    "subs(user_id INT, module TEXT, UNIQUE(user_id, module))",
    "feed(id INTEGER PRIMARY KEY, module TEXT, title TEXT, body TEXT, format TEXT, published_at INT)",
):
    db("CREATE TABLE IF NOT EXISTS " + table)


# ---------- what modules use ----------
def get(name, default=None):
    rows = db("SELECT value FROM variables WHERE name=?", name)
    return json.loads(rows[0]["value"]) if rows else default


def set_var(name, value):
    """Save a variable, then call every on_variable handler watching it."""
    db("INSERT OR REPLACE INTO variables VALUES(?,?)", name, json.dumps(value))
    depth = _depth.get()
    if depth >= 5:
        return log.warning("on_variable chain stopped at %s", name)
    token = _depth.set(depth + 1)
    try:
        for mod in list(MODULES.values()):
            for watched, fn in mod.watchers:
                if watched in (name, "*"):
                    mod.submit(fn, name, value)          # runs in the background
    finally:
        _depth.reset(token)


class Ask:
    """Return this from a command to grab the user's next chat message.
    then(text) receives it and returns a result, or another Ask to keep talking.
    buttons temporarily replace the persistent reply buttons for this question;
    options are (label, value) inline buttons under it that answer it directly.
    Both disappear when the dialog ends."""

    def __init__(self, question, then, buttons=None, options=None):
        self.question, self.then = question, then
        self.buttons, self.options = buttons, options


class Module:
    """Create one per module file:  mod = Module("what it does")"""

    def __init__(self, description=""):
        self.name, self.description = "", description
        self.commands, self.watchers, self.startup, self.timers = {}, [], [], []
        self.uis = {}
        self.active = True
        self.typed = None          # optional parser for "module any words"
        self.main = None          # command run when the user types just the module name
        self.pool = ThreadPoolExecutor(max_workers=4)    # a stuck module only fills its own pool

    def ui(self, output):
        """@mod.ui("site") returns HTML. @mod.ui("telegram") is a handler."""
        return lambda fn: self.uis.setdefault(output, fn)

    def submit(self, fn, *args, **kwargs):
        """Run a sync or async function in this module's pool. Errors are logged."""
        def work():
            try:
                result = fn(*args, **kwargs)
                return asyncio.run(result) if inspect.iscoroutine(result) else result
            except Exception:
                log.exception("module %s failed in %s", self.name, fn.__name__)
                raise
        return self.pool.submit(contextvars.copy_context().run, work)

    def run(self, fn, *args, **kwargs):
        """Like submit, but wait for the result, at most TIMEOUT seconds."""
        return self.submit(fn, *args, **kwargs).result(TIMEOUT)

    def text(self, fn):
        """fn(words) handles whatever the user types after the module name."""
        self.typed = fn
        return fn

    def default(self, fn):
        """Like @mod.command, and also runs when the user types only the module name."""
        self.main = fn.__name__
        return self.command(fn)

    def command(self, fn):
        self.commands[fn.__name__] = fn
        return fn

    def on_variable(self, name):
        """Run fn(name, value) when the variable is saved. "*" watches all of them."""
        return lambda fn: self.watchers.append((name, fn)) or fn

    def on_start(self, fn):
        self.startup.append(fn)
        return fn

    def every(self, seconds):
        """Run fn repeatedly, waiting this long between runs."""
        return lambda fn: self.timers.append((seconds, fn)) or fn

    get = staticmethod(get)
    set = staticmethod(set_var)

    def widget(self, title, html):
        """Create or replace this module's widget on the site. Escape user text in html."""
        WIDGETS[self.name] = {"module": self.name, "title": title, "html": html}

    def publish(self, title, body, format="markdown"):
        db("DELETE FROM feed WHERE module=? AND title=?", self.name, title)
        db("INSERT INTO feed(module,title,body,format,published_at) VALUES(?,?,?,?,?)",
           self.name, title, body, format, int(time.time()))
        for hook in PUBLISH_HOOKS:
            try:
                hook(self.name, title, body, format)
            except Exception:
                log.exception("publish hook failed")

    def info(self, ident):
        actions = []
        for name, fn in self.commands.items():
            fields = []
            for p in inspect.signature(fn).parameters.values():
                kind = {int: "integer", float: "number", bool: "boolean"}.get(p.annotation, "string")
                fields.append({"name": p.name, "label": p.name.replace("_", " ").title(), "type": kind,
                               "prompt": "", "description": "", "required": p.default is p.empty, "options": []})
            actions.append({"id": name, "function": name, "label": name.replace("_", " ").title(),
                            "description": fn.__doc__ or "", "fields": fields})
        return {"id": ident, "name": self.name, "kind": "output" if "site" in self.uis and not self.commands else "input", "version": "1", "enabled": True, "page": "site" in self.uis,
                "description": self.description, "functions": [{"name": n} for n in self.commands],
                "ui": {"actions": actions}}


# ---------- module loading ----------
def load_one(name, path):
    """Import one module file and return its Module object. Raises if it is broken."""
    spec = importlib.util.spec_from_file_location(f"snus_modules.{name}", path)
    code = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(code)
    code.mod.name = name
    return code.mod


def load_modules():
    """Import modules/x.py or modules/x/main.py. A broken module is logged and skipped."""
    sys.modules["server"] = sys.modules[__name__]
    for path in sorted([*ROOT.glob("modules/*.py"), *ROOT.glob("modules/*/main.py")]):
        name = path.parent.name if path.name == "main.py" else path.stem
        try:
            MODULES[name] = load_one(name, path)
        except Exception:
            log.exception("could not load module %s", name)


def start_one(mod):
    """Run startup functions and timers. A replaced module has active=False and stops."""
    def repeat(seconds, fn):
        while True:
            time.sleep(seconds)
            if not mod.active:
                return
            mod.submit(fn).exception()     # wait, so runs never overlap

    for fn in mod.startup:
        mod.submit(fn)
    for seconds, fn in mod.timers:
        threading.Thread(target=repeat, args=(seconds, fn), daemon=True).start()


def start_modules():
    for mod in list(MODULES.values()):
        start_one(mod)


# ---------- GitHub imports ----------
def install_github(url, replace=False):
    """Install https://github.com/OWNER/REPO[/tree/BRANCH[/FOLDER]]. The folder needs main.py."""
    match = re.fullmatch(r"https://github\.com/([\w.-]+)/([\w.-]+?)(?:\.git)?(?:/tree/([\w.-]+)(?:/([\w./-]+))?)?/?", url.strip())
    if not match:
        raise ValueError("use https://github.com/OWNER/REPO or .../tree/BRANCH/FOLDER")
    owner, repo, branch, folder = match.groups()
    name = re.sub(r"\W", "_", (folder or repo).rstrip("/").split("/")[-1].lower())
    target = ROOT / "modules" / name
    if name in ("site", "telegram") or (ROOT / "modules" / f"{name}.py").exists():
        raise ValueError(f"'{name}' is already used by a built-in module")
    if target.exists() and not replace:
        raise ValueError(f"'{name}' is already installed; choose replace to update it")
    with tempfile.TemporaryDirectory(dir=DATA) as tmp:
        archive = Path(tmp) / "repo.tar.gz"
        source = f"https://codeload.github.com/{owner}/{repo}/tar.gz/{branch or 'HEAD'}"
        with urllib.request.urlopen(source, timeout=30) as response:
            archive.write_bytes(response.read(20_000_000))
        with tarfile.open(archive) as tar:
            tar.extractall(Path(tmp) / "x", filter="data")   # blocks paths that escape
        top = next((Path(tmp) / "x").iterdir())
        found = (top / (folder or "")).resolve()
        if not found.is_relative_to(top.resolve()) or not (found / "main.py").is_file():
            raise ValueError("no main.py in that repository folder")
        mod = load_one(name, found / "main.py")      # a broken update keeps the old version
        shutil.rmtree(target, ignore_errors=True)
        shutil.copytree(found, target)
    if name in MODULES:
        MODULES[name].active = False
        WIDGETS.pop(name, None)
    MODULES[name] = load_one(name, target / "main.py")
    start_one(MODULES[name])
    return name


# ---------- shared by the site and the bot ----------
def run_command(mod, fn, raw):
    """Convert text arguments to the annotated types, then run with isolation."""
    params = inspect.signature(fn).parameters
    args = {}
    for name, value in raw.items():
        if name not in params or value == "":        # ignore extras; empty means "use default"
            continue
        kind = params[name].annotation
        if kind is bool:
            value = str(value).lower() in ("true", "yes", "1")
        elif kind in (int, float):
            value = kind(value)
        args[name] = value
    inspect.signature(fn).bind(**args)               # fail early if something is missing
    return mod.run(fn, **args)


def create_user(name, password):
    """The very first account becomes admin. Raises ValueError with a readable message."""
    if not name or len(password) < 6:
        raise ValueError("username and a password of at least 6 characters are required")
    try:
        db("INSERT INTO users(username,password,admin) SELECT ?,?,NOT EXISTS(SELECT 1 FROM users)",
           name, generate_password_hash(password))
    except sqlite3.IntegrityError:
        raise ValueError("username already exists")


def check_login(name, password):
    """Return the user row, or None if the name or password is wrong."""
    rows = db("SELECT * FROM users WHERE username=?", name)
    return rows[0] if rows and check_password_hash(rows[0]["password"], password) else None


# ---------- web ----------
app = Flask(__name__, static_folder=None)
key = DATA / "secret"
if not key.exists():
    key.write_text(secrets.token_hex(32))
app.secret_key = key.read_text()


def ok(**data):
    return jsonify(ok=True, **data)


def fail(message, status=400):
    response = jsonify(ok=False, error=message)
    response.status_code = status
    abort(response)


def user(required=True):
    rows = db("SELECT * FROM users WHERE id=?", session.get("uid"))
    if not rows and required:
        fail("login required", 401)
    return rows[0] if rows else None


def who(u):
    return {"user_id": u["id"], "username": u["username"], "label": u["username"],
            "scopes": ["admin"] if u["admin"] else []}


# ---------- JSON API used by the site ----------
@app.get("/api/bootstrap")
def bootstrap():
    return ok(first_run=not db("SELECT 1 FROM users LIMIT 1"), bot_username=BOT["username"])


@app.post("/api/register")
def register():
    body = request.get_json()
    name, password = body.get("username", "").strip(), body.get("password", "")
    try:
        create_user(name, password)
    except ValueError as error:
        fail(str(error))
    return login()


@app.post("/api/login")
def login():
    body = request.get_json()
    row = check_login(body.get("username", "").strip(), body.get("password", ""))
    if not row:
        fail("wrong username or password", 401)
    session["uid"] = row["id"]
    return ok(**who(row))


@app.post("/api/logout")
def logout():
    session.clear()
    return ok()


@app.get("/api/me")
def me():
    return ok(**who(user()))


@app.post("/api/password")
def change_password():
    u, body = user(), request.get_json()
    if not check_login(u["username"], body.get("current", "")):
        fail("current password is wrong", 403)
    if len(body.get("new", "")) < 6:
        fail("the new password needs at least 6 characters")
    db("UPDATE users SET password=? WHERE id=?", generate_password_hash(body["new"]), u["id"])
    return ok()


@app.route("/api/link", methods=["GET", "DELETE"])
def telegram_link():
    """Is Telegram linked to this account? DELETE unlinks every chat."""
    uid = user()["id"]
    if request.method == "DELETE":
        db("DELETE FROM links WHERE user_id=?", uid)
    return ok(linked=bool(db("SELECT 1 FROM links WHERE user_id=?", uid)), bot=BOT["username"])


@app.get("/api/widgets")
def widgets():
    user()
    return ok(widgets=list(WIDGETS.values()))


@app.get("/api/modules")
def modules():
    user()
    return ok(modules=[m.info(i) for i, m in enumerate(MODULES.values(), 1)])


@app.post("/api/modules/<name>/call")
def call(name):
    u = user()
    body = request.get_json()
    mod = MODULES.get(name) or fail("unknown module", 404)
    fn = mod.commands.get(body.get("function")) or fail("unknown function", 404)
    try:
        CALLER.set(u)
        result = run_command(mod, fn, body.get("args") or {})
    except Exception as error:
        log.exception("%s.%s failed", name, fn.__name__)
        fail(str(error) or "module timed out")
    return reply(u, mod, result)


def reply(u, mod, result):
    """Send a result to the site. An Ask is remembered until the user answers."""
    if isinstance(result, Ask):
        WAITING[u["id"], mod.name] = result.then
        result = {"ask": result.question}
    output = result.get("output") if isinstance(result, dict) else None
    return ok(data=result, output=output, user=u["username"])


@app.post("/api/modules/<name>/answer")
def answer(name):
    u = user()
    mod = MODULES.get(name)
    then = WAITING.pop((u["id"], name), None)
    if not mod or not then:
        fail("nothing is waiting for an answer", 409)
    try:
        CALLER.set(u)
        result = mod.run(then, str(request.get_json().get("text", "")))
    except Exception as error:
        log.exception("%s answer failed", name)
        fail(str(error) or "module timed out")
    return reply(u, mod, result)


@app.post("/api/modules/install")
def install():
    if not user()["admin"]:
        fail("only an admin can install modules", 403)
    body = request.get_json()
    try:
        return ok(name=install_github(body.get("url", ""), bool(body.get("replace"))))
    except Exception as error:
        log.exception("install failed")
        fail(f"install failed: {error}")


@app.get("/api/subscriptions")
def subscriptions():
    rows = db("SELECT module FROM subs WHERE user_id=?", user()["id"])
    names = {r["module"] for r in rows}
    return ok(subscriptions=[m.info(i) for i, m in enumerate(MODULES.values(), 1) if m.name in names])


@app.route("/api/subscriptions/<name>", methods=["POST", "DELETE"])
def subscribe(name):
    uid = user()["id"]
    if request.method == "POST":
        if name not in MODULES:
            fail("unknown module", 404)
        db("INSERT OR IGNORE INTO subs VALUES(?,?)", uid, name)
    else:
        db("DELETE FROM subs WHERE user_id=? AND module=?", uid, name)
    return ok()


# Everyone sees the public feed; "personalized" holds your subscriptions.
@app.get("/api/feed")
def feed():
    u = user(required=False)
    items = db("SELECT * FROM feed ORDER BY published_at DESC LIMIT 100")
    mine = {r["module"] for r in db("SELECT module FROM subs WHERE user_id=?", u["id"])} if u else set()
    for item in items:
        item.update(module_id=0, kind="input", puppet=False)
    return ok(public=items, personalized=[i for i in items if i["module"] in mine], authenticated=bool(u))


# One-time code, valid 10 minutes, sent to the bot as /link CODE.
@app.post("/api/link/code")
def link_code():
    code = secrets.token_hex(4)
    LINK_CODES[code] = (user()["id"], time.time() + 600)
    return ok(code=code, expires_in=600)


@app.get("/outputs/<name>/")
def module_page(name):
    user()
    mod = MODULES.get(name)
    if not mod or "site" not in mod.uis:
        fail("no page for this module", 404)
    try:
        return mod.run(mod.uis["site"])
    except Exception:
        fail("module page failed", 500)


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO)
    load_modules()
    start_modules()
    app.run(host="0.0.0.0", port=8787, threaded=True)
