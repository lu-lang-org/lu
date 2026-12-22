---
title: Quick Start
description: A 5-minute tour of Lu — syntax, error handling, concurrency, HTTP, and packages.
---

## 1. Hello World

Create `hello.lu`:

```lu
fn main() {
    print("hello from Lu")
}
```

Run it directly or compile to a native binary:

```sh
lu run hello.lu
lu build hello.lu -o hello
./hello
```

## 2. Structs, Error Handling & `defer`

```lu
import "std/fs"

struct Config {
    host: str
    port: int
}

fn load_banner(path: str) -> str! uses (fs.read) {
    let f = fs.open(path)?
    defer f.close()
    return f.read_all()
}
```

- `?` propagates errors cleanly to the caller.
- `defer` runs in LIFO order on normal exit, early `return`, `?`, or panic unwind.
- `uses (fs.read)` declares the function's exact capability surface, verified at compile time.

## 3. Structured Concurrency

```lu
fn main() {
    let ch = chan[int](4)
    scope {
        spawn {
            for i in 1..4 {
                ch <- i * 10
            }
            ch.close()
        }
        for v in ch {
            print("got {v}")
        }
    }
}
```

## 4. High-Performance HTTP Server

```lu
import "std/http"

fn main() -> ! {
    http.serve("127.0.0.1:8080", fn(req: Request) -> Response {
        if req.path == "/health" {
            return http.text(200, "ok")
        }
        return http.text(404, "not found")
    })?
}
```

## 5. Packages (`lu.pkg`)

Initialize a new project with capability-gated dependencies:

```sh
lu pkg init my-api
lu pkg lock
lu pkg audit
```

## Next Steps

- Explore the [CLI Reference](../cli/) (`lu test`, `lu fmt`, `lu doc`, `lu lint`, `lu bench`).
- Browse the auto-generated [Standard Library](../../std/http/) and [First-Party Packages](../../packages/pg/).
- Read the full [Language Specification](../../reference/spec/).
