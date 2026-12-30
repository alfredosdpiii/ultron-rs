//! Single-normalization `Host`/`Origin` parsing, `LISTEN_HOSTS`, and unified `HostPolicy`.

pub mod host_name;
pub mod policy;

pub use host_name::{
    HOST_NAME_MAX_BYTES, HOSTS_MAX, LISTEN_HOSTS, ListenHost, NormalizedAuthority, NormalizedOrigin, OriginScheme,
    host_name_of, is_listen_host, is_loopback_or_unspecified_host, public_host_of,
};
pub use policy::{
    HostPolicy, HostPolicyError, SharedHostPolicy, SignInLinkToken, SignInLinks, TemporaryHost, host_link_key,
    monotonic_now_ms,
};
