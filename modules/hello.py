from html import escape

from server import Ask, Module

mod = Module("Example module")


@mod.default
def greet(who: str = "world"):
    """Say hello and remember who was greeted."""
    mod.set("hello.last", who)
    return {"reply": f"Hello {who}"}


@mod.on_variable("hello.last")
def announce(name, value):
    mod.publish("Last greeting", f"Hello **{value}**")


@mod.ui("site")
def page():                                       # /outputs/hello/
    return f"<h1>Hello page</h1><p>Last greeted: {escape(str(mod.get('hello.last', 'nobody')))}</p>"


@mod.command
def chat():
    """A back-and-forth: the module keeps the input until you say bye."""
    def reply(text):
        if text.lower() == "bye":
            return "Bye!"
        return Ask(f"You said: {text}. Say more, or bye.", reply)
    return Ask("Say something.", reply)


@mod.command
def shout(text: str):
    return text.upper()
