// Runs the browser part of a Lu program in Node, against a small DOM, and
// follows a script of steps: `node harness.js <base url or .js file> <steps file>`.
// With a base URL, the program comes from `<base>/app.js`.
//
// Steps, one per line:
//   wait <text>            until the page's HTML contains <text> (5 s at most)
//   change #id <text>      sets the value of an element (`checked` of a
//                          checkbox: "true" or "false") and sends `change`
//   input #id <text>       sets the value and sends `input`
//   key #id <key>          sends `keydown` with the key
//   click #id              sends `click`
//   html                   prints the HTML of #app
//   mark #id               marks the element
//   marked #id             prints whether the element there is still the marked one
"use strict";

const fs = require("fs");
const vm = require("vm");

class Node {
    constructor(type) {
        this.nodeType = type;
        this.childNodes = [];
        this.parentNode = null;
    }
    get lastChild() {
        return this.childNodes[this.childNodes.length - 1] || null;
    }
    detach() {
        if (this.parentNode) this.parentNode.removeChild(this);
    }
    appendChild(c) {
        c.detach();
        this.childNodes.push(c);
        c.parentNode = this;
        return c;
    }
    removeChild(c) {
        const i = this.childNodes.indexOf(c);
        if (i < 0) throw new Error("removeChild: not a child");
        this.childNodes.splice(i, 1);
        c.parentNode = null;
        return c;
    }
    replaceChild(n, o) {
        const i = this.childNodes.indexOf(o);
        if (i < 0) throw new Error("replaceChild: not a child");
        n.detach();
        this.childNodes[this.childNodes.indexOf(o)] = n;
        n.parentNode = this;
        o.parentNode = null;
        return o;
    }
}

class Text extends Node {
    constructor(data) {
        super(3);
        this.data = data;
    }
    html() {
        return this.data.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
    }
}

class Element extends Node {
    constructor(tag) {
        super(1);
        this.localName = tag;
        this.attrs = new Map();
        this.listeners = new Map();
        this.value = "";
        this.checked = false;
    }
    get type() {
        return this.attrs.get("type") || "";
    }
    setAttribute(n, v) {
        this.attrs.set(n, String(v));
    }
    removeAttribute(n) {
        this.attrs.delete(n);
    }
    getAttribute(n) {
        return this.attrs.has(n) ? this.attrs.get(n) : null;
    }
    addEventListener(type, f) {
        if (!this.listeners.has(type)) this.listeners.set(type, []);
        this.listeners.get(type).push(f);
    }
    dispatchEvent(e) {
        e.target = this;
        e.preventDefault = () => {};
        for (const f of this.listeners.get(e.type) || []) f(e);
    }
    html() {
        let out = "<" + this.localName;
        for (const [n, v] of this.attrs) out += ` ${n}="${v.replace(/&/g, "&amp;").replace(/"/g, "&quot;")}"`;
        out += ">";
        for (const c of this.childNodes) out += c.html();
        return out + "</" + this.localName + ">";
    }
    find(id) {
        if (this.attrs.get("id") === id) return this;
        for (const c of this.childNodes) {
            if (c.nodeType === 1) {
                const f = c.find(id);
                if (f) return f;
            }
        }
        return null;
    }
}

const body = new Element("body");
const app = body.appendChild(new Element("div"));
app.setAttribute("id", "app");

globalThis.document = {
    createElement: (tag) => new Element(tag),
    createTextNode: (data) => new Text(data),
    querySelector: (sel) => {
        if (!sel.startsWith("#")) throw new Error("the test DOM only finds `#id`: " + sel);
        return body.find(sel.substring(1));
    },
};

function element(sel) {
    const el = document.querySelector(sel);
    if (!el) throw new Error("no element " + sel);
    return el;
}

function inner(el) {
    return el.childNodes.map((c) => c.html()).join("");
}

async function main() {
    const [source, stepsFile] = process.argv.slice(2);
    const remote = source.startsWith("http");
    globalThis.location = { href: remote ? source + "/" : "http://localhost/" };
    const code = remote ? await (await fetch(source + "/app.js")).text() : fs.readFileSync(source, "utf8");
    vm.runInThisContext(code, { filename: "app.js" });
    const steps = fs.readFileSync(stepsFile, "utf8").split("\n").filter((l) => l.trim() !== "" && !l.startsWith("#"));
    for (const step of steps) {
        const [cmd, ...rest] = step.split(" ");
        if (cmd === "wait") {
            const text = rest.join(" ");
            const start = Date.now();
            while (!inner(app).includes(text)) {
                if (Date.now() - start > 5000) throw new Error(`waited 5 s for \`${text}\`:\n${inner(app)}`);
                await new Promise((r) => setTimeout(r, 10));
            }
        } else if (cmd === "mark") {
            element(rest[0]).marked = true;
        } else if (cmd === "marked") {
            console.log(`marked ${rest[0]}: ${element(rest[0]).marked ? "yes" : "no"}`);
        } else if (cmd === "html") {
            console.log(inner(app));
        } else if (cmd === "click") {
            element(rest[0]).dispatchEvent({ type: "click" });
        } else if (cmd === "key") {
            element(rest[0]).dispatchEvent({ type: "keydown", key: rest[1] });
        } else if (cmd === "change" || cmd === "input") {
            const el = element(rest[0]);
            const text = rest.slice(1).join(" ");
            if (el.type === "checkbox") el.checked = text === "true";
            else el.value = text;
            el.dispatchEvent({ type: cmd });
        } else {
            throw new Error("unknown step: " + step);
        }
    }
    process.exit(0);
}

main().catch((e) => {
    console.error(e.stack || String(e));
    process.exit(1);
});
