# Virtual machines and disks

Not in 0.2.0: this is in [Unreleased](../../CHANGELOG.md#unreleased).

## Azure virtual machines and managed disks

No machine is started. A virtual machine is a record that behaves like Azure's: its power
state, its disks and the resources it refers to. Nothing boots, no extension runs and no disk
holds data.

- **Power.** `start`, `powerOff`, `deallocate`, `restart`, `reapply` and `redeploy` set the
  state the instance view reports. Its disks are `Attached`, or `Reserved` once the machine is
  deallocated.
- **Disks.** Creating a machine creates its OS disk and any empty data disks. Data disks are
  attached and detached by updating the machine or with `attachDetachDataDisks`; each disk
  names its owner in `managedBy`. An attached disk cannot be deleted or taken by another
  machine.
- **Sizes.** A disk only grows. An OS disk, and a data disk growing past 4 TiB, need the
  machine deallocated, as does a change of SKU. `vmSizes` lists a small set of common sizes;
  other `Standard_` and `Basic_` sizes are accepted.
- **References.** A network interface, disk or image id that does not exist, or is in another
  region, is refused. Marketplace image references (publisher, offer, SKU) are not checked.
- **Interfaces.** An interface belongs to one machine at a time, cannot be deleted while
  attached, and is added or removed only while the machine is deallocated.
- **Delete.** Each disk's and interface's `deleteOption` decides whether it goes with the
  machine. By default it stays, detached.

Not implemented: capture, generalize, reimage, patching, maintenance, eviction, boot
diagnostics and disk access (`beginGetAccess`).
