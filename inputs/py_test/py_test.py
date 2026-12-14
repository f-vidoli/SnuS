import snus

mod = snus.Module()


@mod.task
def startup():
    mod.set("py_test.status", {"ready": True, "runtime": "python"})
    mod.log("py_test module started")


@mod.command("ping")
def cmd_ping(ctx):
    greeting = ctx.config.get("greeting", "Pong!")
    target = " ".join(ctx.args).strip()
    text = f"{greeting} ({target})" if target else greeting
    payload = {"greeting": text, "by": ctx.account_hash}
    ctx.set("py_test.ping", payload)
    return snus.ok(text, data=payload)


@mod.command("echo")
def cmd_echo(ctx):
    if not ctx.args:
        return snus.err("Usage: /py_test echo <text>")
    message = " ".join(ctx.args)
    payload = {"text": message, "by": ctx.account_hash}
    ctx.set("py_test.message", payload)
    return snus.ok(f"Saved message: {message}", data=payload)


@mod.command("status")
def cmd_status(ctx):
    entries = dict(ctx.list_by_prefix("py_test."))
    lines = ["py_test entries:"]
    for key, value in sorted(entries.items()):
        lines.append(f"- {key}: {value}")
    return snus.ok("\n".join(lines), data=entries)


@mod.handler("on_message_changed")
def on_message_changed(event):
    mod.log(f"{event.key} changed by {event.source}: {event.new}")


@mod.render_notification
def render_notification(event, account_hash):
    value = event.new
    if isinstance(value, dict) and "text" in value:
        return f"[py_test] New message: {value['text']}"
    return f"[py_test] {event.key} updated: {value}"


mod.run()
