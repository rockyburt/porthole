//! Reading D-Bus properties and calling methods without generated proxies: every source here is read a
//! property at a time, and a missing service, object or property is simply `None` (that sensor isn't
//! reported). Properties aren't cached, so each read is the service's current value.

use std::time::Duration;
use zbus::Connection;
use zbus::OwnedObjectPath;
use zbus::proxy::{Builder, CacheProperties};
use zbus::zvariant::{DynamicDeserialize, DynamicType, Type};

/// How long a service gets to answer before its sensors are skipped this round.
pub const TIMEOUT: Duration = Duration::from_secs(3);

async fn proxy<'a>(
    conn: &Connection,
    dest: &'a str,
    path: &'a str,
    iface: &'a str,
) -> Option<zbus::Proxy<'a>> {
    Builder::new(conn)
        .destination(dest)
        .path(path)
        .interface(iface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}

/// A property's value, or `None` if anything's missing.
pub async fn prop<T>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
) -> Option<T>
where
    T: serde::de::DeserializeOwned + Type,
{
    let fut = async {
        let p = proxy(conn, dest, path, iface).await?;
        p.get_property::<T>(name).await.ok()
    };
    tokio::time::timeout(TIMEOUT, fut).await.ok().flatten()
}

/// A method's answer, or `None`.
pub async fn call<B, R>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Option<R>
where
    B: serde::Serialize + DynamicType,
    R: for<'d> DynamicDeserialize<'d>,
{
    let fut = async {
        let p = proxy(conn, dest, path, iface).await?;
        p.call::<_, B, R>(method, body).await.ok()
    };
    tokio::time::timeout(TIMEOUT, fut).await.ok().flatten()
}

/// An object path property as a string, `None` for the empty path `/` (D-Bus's "no object").
pub async fn object(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    name: &str,
) -> Option<String> {
    let p: OwnedObjectPath = prop(conn, dest, path, iface, name).await?;
    let s = p.as_str();
    (s != "/").then(|| s.to_owned())
}

/// The names on the bus.
pub async fn names(conn: &Connection) -> Vec<String> {
    call(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "ListNames",
        &(),
    )
    .await
    .unwrap_or_default()
}
