# Network, Event Bus & `__FFI`

## `pyro.net` (Networking)

- `pyro.net.connect(opts)` — Opens a network connection.
- `pyro.net.send(id, data)` — Sends data over an active connection.
- `pyro.net.is_active(id)` — Checks whether a connection is active.
- `pyro.net.close(id)` — Closes a connection.

---

## `pyro.bus` (Pub/Sub Event Bus)

Decouple plugins and communicate across modules using `pyro.bus`:

- `pyro.bus.subscribe(topic, callback)` — Subscribes to a named topic.
- `pyro.bus.unsubscribe(id_or_topic)` — Unsubscribes a listener.
- `pyro.bus.publish(topic, payload)` — Publishes an event payload to subscribers.

---

## Built-in `__FFI` (LuaJIT FFI)

Because `pyro` embeds **LuaJIT**, plugins have access to the built-in `__FFI` module for calling C functions and working with native C structs directly from MoonScript or Lua without writing Rust glue code.
