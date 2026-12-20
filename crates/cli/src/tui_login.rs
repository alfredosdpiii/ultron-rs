//! The TUI's subscription (OAuth) login (`runProviderLogin` of experimental/client-tui-auth.ts): the provider's flow
//! runs in this client process, which owns the terminal and the browser. Its steps go to the TUI's login dialog as
//! [`LaneEvent::Login`] and the dialog's answers come back through [`LoginSlot`]; the credential is saved to the
//! profile's `auth.json` as `ModelRuntime.login` saves it. Every provider TypeScript signs in with an account:
//! Anthropic, OpenAI Codex, GitHub Copilot, xAI, Kimi For Coding, Meta, OpenRouter and Radius (the built-in one and
//! models.json `"oauth": "radius"` ones).

use crate::Env;
use ai::auth::{AuthEvent, AuthInteraction, AuthPrompt};
use ai::http::{AbortSignal, BoxFuture};
use interactive::lane::{LaneEvent, LoginEvent, LoginPrompt, LoginStep};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const OAUTH_CALLBACK_PORT_ENV: &str = "ULTRON_OAUTH_CALLBACK_PORT";

/// The logins running now, by id: each one's signal and pending prompt. A login only ever touches its own entry,
/// so one ending (or being answered) never reaches another.
#[derive(Default)]
pub struct LoginSlot {
    logins: Mutex<HashMap<u64, Login>>,
}

struct Login {
    signal: AbortSignal,
    reply: Option<ultron_async::channel::OneshotSender<Option<String>>>,
}

impl LoginSlot {
    /// The dialog's answer to login `id`'s pending prompt; `None` stops the login (`Login cancelled`). A login that
    /// already ended ignores it.
    pub fn reply(&self, id: u64, answer: Option<String>) {
        let sender = {
            let mut logins = self.logins.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(login) = logins.get_mut(&id) else {
                return;
            };
            if answer.is_none() {
                login.signal.abort();
            }
            login.reply.take()
        };
        if let Some(sender) = sender {
            let _ = sender.send(answer);
        }
    }

    fn start(&self, id: u64, signal: AbortSignal) {
        let login = Login { signal, reply: None };
        self.logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, login);
    }

    /// Login `id` waits for an answer on `sender`; false when it is no longer running.
    fn prompting(&self, id: u64, sender: ultron_async::channel::OneshotSender<Option<String>>) -> bool {
        match self
            .logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&id)
        {
            Some(login) => {
                login.reply = Some(sender);
                true
            }
            None => false,
        }
    }

    fn end(&self, id: u64) {
        self.logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }

    /// Whether login `id` is still running (tests).
    pub fn running(&self, id: u64) -> bool {
        self.logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&id)
    }
}

const CANCELLED: &str = "Login cancelled";

/// Whether this client signs in to `provider` with an account.
pub fn supported(env: &Env, provider: &str) -> bool {
    session_core::stored_auth::oauth_handler_with(env, provider, &options(env)).is_some()
}

/// The login's transport and callback port. `ULTRON_OAUTH_CALLBACK_PORT` (a Rust-only test hook) moves a browser
/// login's callback server off its registered port (`0`: any free port), so tests never hold a machine-wide port.
pub fn options(env: &Env) -> session_core::stored_auth::OAuthOptions {
    session_core::stored_auth::OAuthOptions {
        callback_port: (env.var)(OAUTH_CALLBACK_PORT_ENV).and_then(|p| p.trim().parse().ok()),
        ..session_core::stored_auth::OAuthOptions::for_env(env)
    }
}

/// `browserReach()` (utils/remote-browser.ts): `local`, `container` or `ssh`.
pub fn browser_reach(env: &Env) -> String {
    config::browser::browser_reach(&*env.var, &|path| std::path::Path::new(path).exists()).to_string()
}

/// `openBrowser`: hand the address to the desktop's opener, never waiting on it. The opener is found on the run's
/// own PATH (`env`), not this process's: a run whose environment has no PATH (a test's) opens nothing.
pub fn open_browser(env: &Env, url: &str) {
    config::browser::browser_opener(
        (env.var)("PATH"),
        Some(env.home.display().to_string()),
        config::browser::opener_vars(&*env.var),
    )(url);
}

type Send = Arc<dyn Fn(LaneEvent) + std::marker::Send + Sync>;

struct DialogInteraction {
    id: u64,
    send: Send,
    slot: Arc<LoginSlot>,
    signal: AbortSignal,
    reach: String,
    env: Env,
}

pub(crate) fn prompt_view(prompt: AuthPrompt) -> LoginPrompt {
    match prompt {
        AuthPrompt::Select { message, options } => LoginPrompt::Select {
            message,
            options: options.into_iter().map(|o| (o.id, o.label)).collect(),
        },
        AuthPrompt::ManualCode { message, .. } => LoginPrompt::ManualCode { message },
        AuthPrompt::Text { message, placeholder } => LoginPrompt::Text {
            message,
            placeholder,
            secret: false,
        },
        AuthPrompt::Secret { message, placeholder } => LoginPrompt::Text {
            message,
            placeholder,
            secret: true,
        },
    }
}

async fn wait_cancelled(cancel: Option<&AbortSignal>) {
    match cancel {
        Some(cancel) => cancel.cancelled().await,
        None => std::future::pending().await,
    }
}

impl AuthInteraction for DialogInteraction {
    fn prompt<'a>(&'a self, prompt: AuthPrompt, cancel: Option<AbortSignal>) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let view = prompt_view(prompt);
            if self.signal.aborted() || cancel.as_ref().is_some_and(AbortSignal::aborted) {
                return Err(CANCELLED.into());
            }
            let (sender, receiver) = ultron_async::oneshot_channel();
            if !self.slot.prompting(self.id, sender) {
                return Err(CANCELLED.into());
            }
            (self.send)(LaneEvent::Login(self.id, LoginStep::Prompt(view)));
            let mut receiver = std::pin::pin!(receiver);
            let mut sig_cancel = std::pin::pin!(self.signal.cancelled());
            let mut opt_cancel = std::pin::pin!(wait_cancelled(cancel.as_ref()));
            std::future::poll_fn(|cx| {
                use std::future::Future;
                use std::task::Poll;
                if let Poll::Ready(answer) = receiver.as_mut().poll(cx) {
                    return Poll::Ready(match answer {
                        Some(Some(answer)) => Ok(answer),
                        _ => Err(CANCELLED.into()),
                    });
                }
                if sig_cancel.as_mut().poll(cx).is_ready() || opt_cancel.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(CANCELLED.into()));
                }
                Poll::Pending
            })
            .await
        })
    }

    fn notify(&self, event: AuthEvent) {
        let view = match event {
            AuthEvent::AuthUrl { url, instructions } => {
                if self.reach == "local" {
                    open_browser(&self.env, &url);
                }
                LoginEvent::AuthUrl { url, instructions }
            }
            AuthEvent::DeviceCode {
                user_code,
                verification_uri,
                ..
            } => LoginEvent::DeviceCode {
                user_code,
                verification_uri,
            },
            AuthEvent::Info { message } => LoginEvent::Info {
                message,
                links: Vec::new(),
            },
            AuthEvent::Progress { message } => LoginEvent::Progress(message),
        };
        (self.send)(LaneEvent::Login(self.id, LoginStep::Event(view)));
    }

    fn signal(&self) -> Option<AbortSignal> {
        Some(self.signal.clone())
    }
}

/// Run `provider`'s account login `id` on its own thread. On success the credential is in `auth.json` and `saved`
/// runs (the statuses and catalog that follow a login); a failure reports `Error: Failed to login to <name>:
/// <error>`, a cancel nothing.
pub fn start(
    env: Env,
    id: u64,
    provider: String,
    name: String,
    send: Send,
    slot: Arc<LoginSlot>,
    saved: Box<dyn FnOnce() + std::marker::Send>,
) {
    let options = options(&env);
    start_with(env, id, provider, name, send, slot, saved, options);
}

fn run_oauth_login(
    env: &Env,
    provider: &str,
    name: &str,
    options: &session_core::stored_auth::OAuthOptions,
    interaction: &DialogInteraction,
    signal: &AbortSignal,
) -> Result<(), String> {
    let oauth = session_core::stored_auth::oauth_handler_with(env, provider, options)
        .ok_or_else(|| format!("{name} does not support oauth login"))?;
    let credential = ultron_async::block_on(oauth.login(interaction))?;
    if signal.aborted() {
        return Err(CANCELLED.into());
    }
    let auth = config::paths::AgentPaths::new(env.agent_dir()).auth();
    config::auth::AuthStorage::create(auth)
        .modify(provider, |_| Some(credential.to_json()))
        .map(|_| ())
}

/// [`start`] with the provider reached through `options` (tests answer its endpoints).
#[expect(
    clippy::too_many_arguments,
    reason = "internal wiring helper; parameters match distinct caller inputs"
)]
pub fn start_with(
    env: Env,
    id: u64,
    provider: String,
    name: String,
    send: Send,
    slot: Arc<LoginSlot>,
    saved: Box<dyn FnOnce() + std::marker::Send>,
    options: session_core::stored_auth::OAuthOptions,
) {
    let reach = browser_reach(&env);
    let signal = AbortSignal::new();
    slot.start(id, signal.clone());
    send(LaneEvent::Login(
        id,
        LoginStep::Started {
            name: name.clone(),
            reach: reach.clone(),
        },
    ));
    std::thread::spawn(move || {
        let interaction = DialogInteraction {
            id,
            send: send.clone(),
            slot: slot.clone(),
            signal: signal.clone(),
            reach,
            env: env.clone(),
        };
        let outcome = run_oauth_login(&env, &provider, &name, &options, &interaction, &signal);
        slot.end(id);
        send(LaneEvent::Login(id, LoginStep::Finished));
        match outcome {
            Ok(()) => saved(),
            Err(error) if error == CANCELLED || signal.aborted() => {}
            Err(error) => send(LaneEvent::Status(format!("Error: Failed to login to {name}: {error}"))),
        }
    });
}
