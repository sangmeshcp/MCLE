# Virtual machines and disks

Needs MCLE 0.3.0 or later.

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

## Azure virtual machine scale sets

Uniform scale sets work through `Microsoft.Compute/virtualMachineScaleSets`. As with single
machines, nothing boots.

- **Instances** follow `sku.capacity`. They are numbered from 0 and an id is never reused;
  scaling in removes the highest ids. `delete` and `deleteInstances` lower the capacity.
- **Model.** With `upgradePolicy.mode` `Automatic`, a change to the model or size applies to
  every instance at once. Otherwise instances report `latestModelApplied: false` until
  `manualupgrade` (`update_instances`). `Rolling` is stored but not rolled out.
- **Power.** `start`, `powerOff`, `deallocate` and `restart`, on the set, on chosen instances
  or on one instance, set the state each instance view reports.
- **Extensions** are part of the model; none of them runs.
- A NIC configuration must name a subnet that exists.

Not implemented: Flexible orchestration with a model or capacity (refused), instance network
interfaces and disks, rolling upgrades, reimage, maintenance, and extensions on one instance.
Autoscale settings are stored and change no capacity.
