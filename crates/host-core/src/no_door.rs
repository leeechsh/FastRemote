//! `door` without 外网直连 (the feature `p2p`): there is none. FastRemote comes from other networks
//! through FastPeer (`remote`).

use crate::server::Server;
use anyhow::{bail, Result};
use std::sync::Arc;
use uulan_core::code::Code;
use uulan_core::known::DoorAt;

#[derive(Default)]
pub(crate) struct Doorway;

impl Doorway {
    pub fn at(&self) -> DoorAt {
        DoorAt::default()
    }
}

impl Server {
    pub fn set_p2p(self: &Arc<Self>, code: Option<&Code>) -> Result<()> {
        match code {
            Some(_) => bail!("这个版本没有外网直连"),
            None => Ok(()),
        }
    }
}
