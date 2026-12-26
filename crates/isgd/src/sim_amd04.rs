use crate::service::Service;
use isg_amdgpu::SimAmdFault;
use isg_protocol::{IsgError, IsgResult, SimFault};

fn translate_sim_amd_fault(fault: &SimFault) -> IsgResult<SimAmdFault> {
    match fault {
        SimFault::LoseDevice => Ok(SimAmdFault::LoseDevice),
        SimFault::Reconnect => Ok(SimAmdFault::Reconnect),
        SimFault::ReplaceDevice { uuid } => Ok(SimAmdFault::ReplaceDevice { uuid: uuid.clone() }),
        SimFault::AmdTuningFault { read, write } => Ok(SimAmdFault::AmdTuningFault {
            read: *read,
            write: *write,
        }),
        SimFault::AmdTuningCaps { capabilities } => Ok(SimAmdFault::AmdTuningCaps {
            capabilities: capabilities.clone(),
        }),
        SimFault::AmdScenario { scenario } => Ok(SimAmdFault::Scenario(*scenario)),
        SimFault::Temperature { c } => Ok(SimAmdFault::Temperature { c: *c }),
        SimFault::Stale { metric } => Ok(SimAmdFault::Stale {
            metric: metric.clone(),
        }),
        SimFault::ClearFaults => Ok(SimAmdFault::ClearFaults),
        _ => Err(IsgError::unsupported(
            "fault is not supported for the simulated AMD GPU",
        )),
    }
}

impl Service {
    pub(crate) fn inject_sim_amd(&mut self, fault: &SimFault) -> IsgResult<()> {
        if !self.opts.sim {
            return Err(IsgError::unsupported("fault injection requires --sim"));
        }
        let translated = translate_sim_amd_fault(fault)?;
        let next_generation = self.gpu04.alloc_generation()?;
        let amd = self
            .gpu04
            .sim_amd_mut()
            .ok_or_else(|| IsgError::unsupported("simulated AMD GPU is unavailable"))?;
        amd.inject(translated, next_generation)
    }
}
