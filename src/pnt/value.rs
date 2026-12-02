use mlua::prelude::*;

/// Recursive value model for zero-loss transfer between LuaJIT VMs and Rust async tasks.
/// Supports full JSON types plus 64-bit integer precision and raw binary packets (`Bytes`).
#[derive(Clone, Debug, PartialEq)]
pub enum NetValue {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    Array(Vec<NetValue>),
    Map(Vec<(String, NetValue)>),
}

impl NetValue {
    /// Converts a `mlua::Value` into a thread-safe `NetValue`.
    pub fn from_lua(val: LuaValue) -> LuaResult<Self> {
        match val {
            LuaValue::Nil => Ok(NetValue::Nil),
            LuaValue::Boolean(b) => Ok(NetValue::Bool(b)),
            LuaValue::Integer(i) => Ok(NetValue::Int(i)),
            LuaValue::Number(n) => Ok(NetValue::Float(n)),
            LuaValue::String(s) => {
                let bytes = s.as_bytes();
                match std::str::from_utf8(&bytes) {
                    Ok(txt) => Ok(NetValue::Str(txt.to_owned())),
                    Err(_) => Ok(NetValue::Bytes(bytes.to_vec())),
                }
            }
            LuaValue::Table(tbl) => {
                let len = tbl.raw_len();
                if len == 0 {
                    let mut map = Vec::new();
                    for pair in tbl.pairs::<LuaValue, LuaValue>() {
                        let (k, v) = pair?;
                        if let Some(key) = lua_key_to_string(k)? {
                            map.push((key, Self::from_lua(v)?));
                        }
                    }
                    map.sort_by(|a, b| a.0.cmp(&b.0));
                    return Ok(NetValue::Map(map));
                }
                let mut is_array = true;
                let mut count = 0_usize;
                for pair in tbl.pairs::<LuaValue, LuaValue>() {
                    let (k, _) = pair?;
                    count += 1;
                    if let LuaValue::Integer(idx) = k {
                        if idx < 1 || (idx as usize) > len {
                            is_array = false;
                        }
                    } else {
                        is_array = false;
                    }
                }
                if is_array && count == len {
                    let mut arr = Vec::with_capacity(len);
                    for i in 1..=len {
                        let v: LuaValue = tbl.raw_get(i)?;
                        arr.push(Self::from_lua(v)?);
                    }
                    Ok(NetValue::Array(arr))
                } else {
                    let mut map = Vec::with_capacity(count);
                    for pair in tbl.pairs::<LuaValue, LuaValue>() {
                        let (k, v) = pair?;
                        if let Some(key) = lua_key_to_string(k)? {
                            map.push((key, Self::from_lua(v)?));
                        }
                    }
                    map.sort_by(|a, b| a.0.cmp(&b.0));
                    Ok(NetValue::Map(map))
                }
            }
            _ => Err(LuaError::RuntimeError(
                "unsupported value type for NetValue".into(),
            )),
        }
    }

    /// Materializes this `NetValue` inside the target `Lua` VM.
    pub fn to_lua(&self, lua: &Lua) -> LuaResult<LuaValue> {
        match self {
            NetValue::Nil => Ok(LuaValue::Nil),
            NetValue::Bool(b) => Ok(LuaValue::Boolean(*b)),
            NetValue::Int(i) => Ok(LuaValue::Integer(*i)),
            NetValue::Float(f) => Ok(LuaValue::Number(*f)),
            NetValue::Str(s) => Ok(LuaValue::String(lua.create_string(s.as_bytes())?)),
            NetValue::Bytes(b) => Ok(LuaValue::String(lua.create_string(b)?)),
            NetValue::Array(arr) => {
                let tbl = lua.create_table_with_capacity(arr.len(), 0)?;
                for (i, item) in arr.iter().enumerate() {
                    tbl.raw_set(i + 1, item.to_lua(lua)?)?;
                }
                Ok(LuaValue::Table(tbl))
            }
            NetValue::Map(entries) => {
                let tbl = lua.create_table_with_capacity(0, entries.len())?;
                for (k, v) in entries {
                    tbl.set(k.as_str(), v.to_lua(lua)?)?;
                }
                Ok(LuaValue::Table(tbl))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_net_value_lua_roundtrip() {
        let lua = Lua::new();
        let val = NetValue::Map(vec![
            ("levels".into(), NetValue::Array(vec![NetValue::Int(1), NetValue::Int(2)])),
            ("ok".into(), NetValue::Bool(true)),
            ("price".into(), NetValue::Int(75000)),
            ("ratio".into(), NetValue::Float(1.25)),
            ("raw".into(), NetValue::Bytes(vec![0xff, 0x00, 0xfe])),
            ("sym".into(), NetValue::Str("005930".into())),
        ]);
        let lua_v = val.to_lua(&lua).unwrap();
        let round = NetValue::from_lua(lua_v).unwrap();
        assert_eq!(round, val);
    }

    #[test]
    fn test_net_value_empty_and_mixed_table() {
        let lua = Lua::new();
        let empty = lua.create_table().unwrap();
        assert_eq!(NetValue::from_lua(LuaValue::Table(empty)).unwrap(), NetValue::Map(vec![]));

        let mixed = lua.load(r#"return { "a", extra = 42 }"#).eval::<LuaValue>().unwrap();
        assert_eq!(
            NetValue::from_lua(mixed).unwrap(),
            NetValue::Map(vec![
                ("1".into(), NetValue::Str("a".into())),
                ("extra".into(), NetValue::Int(42)),
            ])
        );
    }
}

fn lua_key_to_string(k: LuaValue) -> LuaResult<Option<String>> {
    Ok(match k {
        LuaValue::String(s) => Some(s.to_str()?.to_owned()),
        LuaValue::Integer(i) => Some(i.to_string()),
        LuaValue::Number(n) => Some(n.to_string()),
        LuaValue::Boolean(b) => Some(b.to_string()),
        _ => None,
    })
}
