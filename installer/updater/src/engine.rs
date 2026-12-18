// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    policy::{self, Installation, Release, Update},
    Result,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Artifact {
    Helper,
    Bundle,
}

pub trait Platform {
    fn installation(&mut self) -> Result<Option<Installation>>;
    fn latest(&mut self) -> Result<Release>;
    fn stage(&mut self, update: &Update) -> Result<()>;
    fn verify(&mut self, artifact: Artifact, update: &Update) -> Result<()>;
    fn start(&mut self, update: &Update) -> Result<()>;
    fn commit(&mut self) -> Result<()>;
    fn cancel(&mut self);
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Created,
    Checked,
    Prepared,
    Started,
    Committed,
    Cancelled,
}

pub struct Engine<P: Platform> {
    pub platform: P,
    state: State,
    installation: Option<Installation>,
    update: Option<Update>,
}

impl<P: Platform> Engine<P> {
    pub fn new(platform: P) -> Self {
        Self {
            platform,
            state: State::Created,
            installation: None,
            update: None,
        }
    }
    pub fn check(&mut self) -> Result<Option<Update>> {
        if self.state != State::Created {
            return Err("check already completed".into());
        }
        self.state = State::Checked;
        if let Some(install) = self.platform.installation()? {
            if policy::eligible(&install) {
                self.update = policy::select(&self.platform.latest()?, &install)?;
                self.installation = Some(install);
            }
        }
        Ok(self.update.clone())
    }
    pub fn prepare(&mut self) -> Result<()> {
        if self.state != State::Checked {
            return Err("not checked".into());
        }
        let update = self.update.as_ref().ok_or("no update")?;
        let installed = self
            .platform
            .installation()?
            .ok_or("installation disappeared")?;
        if !policy::eligible(&installed)
            || self
                .installation
                .as_ref()
                .map(|i| (i.family.as_str(), i.version))
                != Some((installed.family.as_str(), installed.version))
            || policy::select(&self.platform.latest()?, &installed)?.as_ref() != Some(update)
        {
            return Err("release or installation changed; check again".into());
        }
        let result = self
            .platform
            .stage(update)
            .and_then(|_| self.platform.verify(Artifact::Helper, update))
            .and_then(|_| self.platform.verify(Artifact::Bundle, update));
        if let Err(e) = result {
            self.cancel();
            return Err(e);
        }
        self.state = State::Prepared;
        Ok(())
    }
    pub fn start(&mut self) -> Result<()> {
        if self.state != State::Prepared {
            return Err("not prepared".into());
        }
        match self
            .platform
            .start(self.update.as_ref().ok_or("no update")?)
        {
            Ok(()) => {
                self.state = State::Started;
                Ok(())
            }
            Err(e) => {
                self.cancel();
                Err(e)
            }
        }
    }
    pub fn commit(&mut self) -> Result<()> {
        if self.state != State::Started {
            return Err("helper not ready".into());
        }
        self.platform.commit()?;
        self.state = State::Committed;
        Ok(())
    }
    pub fn cancel(&mut self) {
        if self.state != State::Committed && self.state != State::Cancelled {
            self.platform.cancel();
            self.state = State::Cancelled;
        }
    }
    pub fn update(&self) -> Option<&Update> {
        self.update.as_ref()
    }
}

impl<P: Platform> Drop for Engine<P> {
    fn drop(&mut self) {
        self.cancel();
    }
}
