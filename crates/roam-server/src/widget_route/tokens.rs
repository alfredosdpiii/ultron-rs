use crate::widget_route::framing::validate_framer_origin;
use crate::widget_route::types::{DEFAULT_TOKEN_TTL_MS, IssuedLoadToken, WidgetRouteError};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumedToken {
    pub widget_id: String,
    pub version: u64,
    pub principal: String,
    pub framer_origin: Option<String>,
}

#[derive(Clone, Debug)]
struct StoredToken {
    widget_id: String,
    version: u64,
    principal: String,
    framer_origin: Option<String>,
    expires_at_ms: u64,
    consumed: bool,
}

#[derive(Default, Debug)]
pub struct OneTimeTokenStore {
    tokens: BTreeMap<String, StoredToken>,
}

impl OneTimeTokenStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(
        &mut self,
        widget_id: &str,
        version: u64,
        principal: &str,
        framer_origin: Option<&str>,
        now_ms: u64,
        ttl_ms: Option<u64>,
    ) -> Result<IssuedLoadToken, WidgetRouteError> {
        let validated_framer = match framer_origin {
            Some(raw) if !raw.trim().is_empty() => Some(
                validate_framer_origin(raw)
                    .ok_or_else(|| WidgetRouteError::BadRequest("invalid framer origin".to_owned()))?,
            ),
            _ => None,
        };
        let token = generate_token()?;
        let expires_at_ms = now_ms.saturating_add(ttl_ms.unwrap_or(DEFAULT_TOKEN_TTL_MS).max(1_000));
        self.tokens.insert(
            token.clone(),
            StoredToken {
                widget_id: widget_id.to_owned(),
                version,
                principal: principal.to_owned(),
                framer_origin: validated_framer.clone(),
                expires_at_ms,
                consumed: false,
            },
        );
        let load_url = format!("/_ultron-roam/widgets/frame/{widget_id}/{version}/{token}");
        Ok(IssuedLoadToken {
            token,
            widget_id: widget_id.to_owned(),
            version,
            principal: principal.to_owned(),
            framer_origin: validated_framer,
            load_url,
            issued_at_ms: now_ms,
            expires_at_ms,
        })
    }

    pub fn consume(
        &mut self,
        token: &str,
        expected_widget_id: &str,
        expected_version: u64,
        now_ms: u64,
    ) -> Result<ConsumedToken, WidgetRouteError> {
        let Some(entry) = self.tokens.get_mut(token) else {
            return Err(WidgetRouteError::Forbidden(
                "unknown or invalid widget load token".to_owned(),
            ));
        };
        if entry.consumed {
            return Err(WidgetRouteError::Forbidden("widget load token already used".to_owned()));
        }
        if now_ms > entry.expires_at_ms {
            entry.consumed = true;
            return Err(WidgetRouteError::Forbidden("widget load token expired".to_owned()));
        }
        if entry.widget_id != expected_widget_id || entry.version != expected_version {
            return Err(WidgetRouteError::Forbidden(
                "widget load token does not match requested widget version".to_owned(),
            ));
        }
        entry.consumed = true;
        Ok(ConsumedToken {
            widget_id: entry.widget_id.clone(),
            version: entry.version,
            principal: entry.principal.clone(),
            framer_origin: entry.framer_origin.clone(),
        })
    }

    pub fn revoke_for_principal(&mut self, widget_id: &str, principal: &str) {
        for entry in self.tokens.values_mut() {
            if entry.widget_id == widget_id && entry.principal == principal {
                entry.consumed = true;
            }
        }
    }

    pub fn prune_expired(&mut self, now_ms: u64) {
        self.tokens
            .retain(|_, entry| !entry.consumed && now_ms <= entry.expires_at_ms);
    }
}

fn generate_token() -> Result<String, WidgetRouteError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| WidgetRouteError::Internal(format!("token entropy failed: {err}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}
