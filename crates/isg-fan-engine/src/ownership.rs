use isg_protocol::{DeviceIdentity, ErrorKind, FanOwner, IsgError, IsgResult, Setting};

fn conflict(message: &str) -> IsgError {
    IsgError::new(ErrorKind::Conflict, message)
}

fn observed_percent(observed: &Setting, index: u32) -> IsgResult<Option<u8>> {
    match observed {
        Setting::Fan {
            index: got,
            percent,
        } if *got == index && percent.is_none_or(|p| p <= 100) => Ok(*percent),
        _ => Err(IsgError::new(
            ErrorKind::Readback,
            "expected fresh mode and target for this fan index",
        )),
    }
}

fn check_binding(owner: &FanOwner, device: &DeviceIdentity) -> IsgResult<()> {
    if owner.identity.uuid.is_empty()
        || owner.identity.uuid != device.uuid
        || owner.identity.bdf != device.bdf
    {
        return Err(conflict(
            "fan owner belongs to a different physical GPU or PCI location",
        ));
    }
    if owner.session.is_empty()
        || owner.expected_percent > 100
        || owner.previous_percent.is_some_and(|p| p > 100)
    {
        return Err(IsgError::invalid("invalid persisted fan ownership"));
    }
    Ok(())
}

fn owns_manual_target(owner: &FanOwner, percent: u8) -> bool {
    owner.expected_percent == percent || owner.previous_percent == Some(percent)
}

/// Prepare a write-ahead ownership record under the daemon's exclusive device
/// coordinator. The caller freshly reads the channel, persists the returned
/// record, then dispatches the manual write. If persistence fails, it issues
/// zero hardware writes. A fresh automatic channel can be acquired. Only the
/// current session can update a manual channel it already owns.
pub fn prepare_fan_write(
    identity: &DeviceIdentity,
    index: u32,
    percent: u8,
    session: &str,
    observed: &Setting,
    owner: Option<&FanOwner>,
) -> IsgResult<FanOwner> {
    if identity.uuid.is_empty() || session.is_empty() || percent > 100 {
        return Err(IsgError::invalid(
            "fan ownership requires a GPU UUID, session and valid target",
        ));
    }
    let current = observed_percent(observed, index)?;
    match owner {
        Some(owner) => {
            check_binding(owner, identity)?;
            if owner.index != index
                || owner.session != session
                || owner.identity.generation != identity.generation
            {
                return Err(conflict(
                    "fan write uses a different session, generation or index",
                ));
            }
            if !current.is_some_and(|p| owns_manual_target(owner, p)) {
                return Err(conflict(
                    "fan mode or target changed since the last owned write",
                ));
            }
        }
        None if current.is_some() => {
            return Err(conflict("fan is already under external manual control"))
        }
        None => {}
    }
    Ok(FanOwner {
        identity: identity.clone(),
        index,
        expected_percent: percent,
        // While the write is in flight either side of this owned transition
        // may still be on the device after a crash.
        previous_percent: current.filter(|&p| p != percent),
        session: session.to_owned(),
    })
}

/// After a manual write, persist this settled record only when a fresh read of
/// the same binding confirms its target. This retires the former target so a
/// later external change back to that percentage will be respected.
pub fn confirm_fan_write(
    owner: &FanOwner,
    device: &DeviceIdentity,
    observed: &Setting,
) -> IsgResult<FanOwner> {
    check_binding(owner, device)?;
    if owner.identity.generation != device.generation {
        return Err(conflict(
            "fan write acknowledgement belongs to an old generation",
        ));
    }
    if observed_percent(observed, owner.index)? != Some(owner.expected_percent) {
        return Err(IsgError::new(
            ErrorKind::Readback,
            "fan manual mode and target were not confirmed",
        ));
    }
    let mut settled = owner.clone();
    settled.previous_percent = None;
    Ok(settled)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FanRelease {
    AlreadyAuto,
    Restore(Setting),
    External,
}

/// Shared release decision for normal disable/exit and independent recovery.
/// First fence old writers, drain in-flight writes, freshly enumerate/bind
/// `device`, check restore-auto capability and read the channel. A new binding
/// generation is valid for recovery of the same physical UUID at the same PCI
/// location. Live writes and confirmations still require the original generation.
///
/// `AlreadyAuto` completes the record without a write. For `Restore`, the
/// caller sends the returned setting and removes the record only after a fresh
/// automatic-mode readback. On `External`, it retires this ownership and leaves
/// the observed controller in charge. An inaccessible device, ambiguous write
/// or failed verification retains the journal for subsequent reconciliation.
pub fn fan_release_action(
    owner: &FanOwner,
    device: &DeviceIdentity,
    observed: &Setting,
) -> IsgResult<FanRelease> {
    check_binding(owner, device)?;
    Ok(match observed_percent(observed, owner.index)? {
        None => FanRelease::AlreadyAuto,
        Some(p) if owns_manual_target(owner, p) => FanRelease::Restore(Setting::Fan {
            index: owner.index,
            percent: None,
        }),
        Some(_) => FanRelease::External,
    })
}
