//! Starts the model only when a stage actually needs it (a night with no new mail may not), switches the
//! power profile for the duration, and stops the model again afterwards if we started it.
use crate::cleanup;
use crate::common::*;
use crate::llm::{self, Proc};
use crate::stats::{on_battery, power_back, power_for, Live};
use crate::tune::Tune;
use std::sync::Arc;

pub struct Backend {
    tune: Arc<Tune>,
    live: Arc<Live>,
    pub proc: Option<Arc<Proc>>,
    started: bool,
}

impl Backend {
    pub fn new(tune: &Arc<Tune>, live: &Arc<Live>) -> Self {
        Backend { tune: tune.clone(), live: live.clone(), proc: None, started: false }
    }

    pub fn ensure(&mut self) -> Res<()> {
        if self.started {
            if !llm::server_up(&self.tune) {
                self.again(&self.tune.clone())?; // e.g. another brief process stopped the one we were sharing
            }
            return Ok(());
        }
        if self.tune.on("runtime", "fail_if_on_battery") && on_battery() {
            return fail("on battery and fail_if_on_battery = true in tune.toml");
        }
        if !self.tune.is_remote() {
            power_for(&self.tune, &self.live); // a remote model doesn't use this machine's CPU
        }
        log(format!("{} {}...", if self.tune.is_remote() { "checking the remote" } else { "loading" }, self.tune.model_name()));
        self.again(&self.tune.clone())
    }

    /// For chat: the model loads while you type.
    pub fn start_early(&mut self) -> Res<()> {
        if !self.tune.is_remote() {
            power_for(&self.tune, &self.live);
        }
        self.proc = llm::start_server(&self.tune, false)?;
        self.started = true;
        Ok(())
    }

    /// Start (or find) the server for these settings.
    pub fn again(&mut self, tune: &Arc<Tune>) -> Res<()> {
        self.tune = tune.clone();
        self.proc = llm::start_server(tune, true)?;
        self.started = true;
        Ok(())
    }

    /// New launch settings (e.g. /set server.threads=3 in chat).
    pub fn restart(&mut self, tune: &Arc<Tune>) -> Res<()> {
        cleanup::stop_model();
        self.again(tune)
    }

    pub fn close(&mut self) {
        cleanup::stop_model();
        self.proc = None;
        power_back();
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.close();
    }
}
