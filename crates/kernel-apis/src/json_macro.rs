/// Local `json!` macro producing `ultron_json::JsonValue` without `serde_json`.
macro_rules! json {
    (null) => {
        ::ultron_json::JsonValue::Null
    };

    (true) => {
        ::ultron_json::JsonValue::Bool(true)
    };

    (false) => {
        ::ultron_json::JsonValue::Bool(false)
    };

    ([]) => {
        ::ultron_json::JsonValue::Array(::std::vec::Vec::new())
    };

    ([ $($tt:tt)+ ]) => {
        ::ultron_json::JsonValue::Array(json!(@array [] $($tt)+))
    };

    ({}) => {
        ::ultron_json::JsonValue::Object(::ultron_json::JsonMap::new())
    };

    ({ $($tt:tt)+ }) => {
        ::ultron_json::JsonValue::Object({
            let mut map = ::ultron_json::JsonMap::new();
            json!(@object map () ($($tt)+) ($($tt)+));
            map
        })
    };

    ($other:expr) => {
        ::ultron_json::JsonEncode::to_json(&($other))
    };

    (@array [$($elems:expr,)*]) => {
        vec![$($elems,)*]
    };

    (@array [$($elems:expr),*]) => {
        vec![$($elems),*]
    };

    (@array [$($elems:expr,)*] null $($rest:tt)*) => {
        json!(@array [$($elems,)* json!(null)] $($rest)*)
    };

    (@array [$($elems:expr,)*] true $($rest:tt)*) => {
        json!(@array [$($elems,)* json!(true)] $($rest)*)
    };

    (@array [$($elems:expr,)*] false $($rest:tt)*) => {
        json!(@array [$($elems,)* json!(false)] $($rest)*)
    };

    (@array [$($elems:expr,)*] [$($array:tt)*] $($rest:tt)*) => {
        json!(@array [$($elems,)* json!([$($array)*])] $($rest)*)
    };

    (@array [$($elems:expr,)*] {$($map:tt)*} $($rest:tt)*) => {
        json!(@array [$($elems,)* json!({$($map)*})] $($rest)*)
    };

    (@array [$($elems:expr,)*] $next:expr, $($rest:tt)*) => {
        json!(@array [$($elems,)* json!($next),] $($rest)*)
    };

    (@array [$($elems:expr,)*] $last:expr) => {
        json!(@array [$($elems,)* json!($last)])
    };

    (@array [$($elems:expr),*] , $($rest:tt)*) => {
        json!(@array [$($elems,)*] $($rest)*)
    };

    (@object $map:ident () () ()) => {};

    (@object $map:ident ($($key:tt)+) (: null $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!(null));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: true $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!(true));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: false $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!(false));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: [$($array:tt)*] $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!([$($array)*]));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: {$($inner:tt)*} $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!({$($inner)*}));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: $value:expr , $($rest:tt)*) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!($value));
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)+) (: $value:expr) $copy:tt) => {
        $map.insert(::std::string::String::from($($key)+), json!($value));
    };

    (@object $map:ident () (, $($rest:tt)*) $copy:tt) => {
        json!(@object $map () ($($rest)*) ($($rest)*));
    };

    (@object $map:ident ($($key:tt)*) ($tt:tt $($rest:tt)*) $copy:tt) => {
        json!(@object $map ($($key)* $tt) ($($rest)*) ($($rest)*));
    };
}
