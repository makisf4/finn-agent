//! Interactive confirmation gate for high-impact, hard-to-reverse tool calls.
//!
//! Confirmation is layered *after* deterministic authorization. It can only
//! turn an already-authorized action into a denied one (or an allowed one once
//! the user says yes); it can never grant a capability that authorization
//! denied. This narrows the residual risk from ambiguous natural-language
//! intent without weakening the security boundary.

use std::io::{self, Write};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Confirmation {
    Approved,
    Declined,
    Unavailable,
}

impl Confirmation {
    pub fn from_answer(answer: Option<bool>) -> Self {
        match answer {
            Some(true) => Self::Approved,
            Some(false) => Self::Declined,
            None => Self::Unavailable,
        }
    }
}

/// How the running session resolves a confirmation request.
#[derive(Clone)]
pub enum Confirmer {
    /// Prompt the user on the terminal and read a yes/no answer.
    Interactive,
    /// Deny without prompting. Used for one-shot CLI and image tasks where no
    /// interactive terminal is available to answer.
    AutoDeny,
    /// Native app confirmations preserve the same post-authorization gate.
    Desktop(std::sync::Arc<crate::desktop::ConfirmationBridge>),
    /// Allow without prompting. Test-only; never constructed by the binary.
    #[cfg(test)]
    AutoAllow,
}

impl Confirmer {
    pub fn interactive() -> Self {
        Self::Interactive
    }

    pub fn auto_deny() -> Self {
        Self::AutoDeny
    }

    /// The action should describe the exact side effect being approved.
    pub async fn confirm(&self, action: &str) -> Confirmation {
        self.ask(&format!("Confirm {action}?")).await
    }

    pub async fn ask(&self, question: &str) -> Confirmation {
        match self {
            Self::Interactive => prompt_terminal(question.to_owned()).await,
            Self::AutoDeny => Confirmation::Unavailable,
            Self::Desktop(bridge) => bridge.ask(question).await,
            #[cfg(test)]
            Self::AutoAllow => Confirmation::Approved,
        }
    }
}

/// Read on a blocking thread so waiting for stdin does not stall the runtime.
async fn prompt_terminal(question: String) -> Confirmation {
    tokio::task::spawn_blocking(move || {
        print!("\n{question} [y/N] ");
        if io::stdout().flush().is_err() {
            return Confirmation::Unavailable;
        }
        let mut answer = String::new();
        match io::stdin().read_line(&mut answer) {
            Ok(0) | Err(_) => Confirmation::Unavailable,
            Ok(_) if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") => {
                Confirmation::Approved
            }
            Ok(_) => Confirmation::Declined,
        }
    })
    .await
    .unwrap_or(Confirmation::Unavailable)
}
