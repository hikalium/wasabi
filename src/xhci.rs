extern crate alloc;

use crate::allocator::ALLOCATOR;
use crate::bits::extract_bits;
use crate::executor::sleep;
use crate::executor::spawn_global;
use crate::executor::with_timeout;
use crate::executor::yield_execution;
use crate::info;
use crate::keyboard::UsbKeyboardDriver;
use crate::mmio::IoBox;
use crate::mmio::Mmio;
use crate::mutex::Mutex;
use crate::nic::UsbNcmDriver;
use crate::pci::BarMem64;
use crate::pci::BusDeviceFunction;
use crate::pci::ClassCode;
use crate::pci::Pci;
use crate::pci::VendorDeviceId;
use crate::result::Result;
use crate::tablet::UsbTabletDriver;
use crate::usb;
use crate::usb::UsbDescriptor;
use crate::usb::UsbDeviceDescriptor;
use crate::usb::UsbDeviceDriver;
use crate::volatile::Volatile;
use crate::warn;
use crate::x86::busy_loop_hint;
use crate::x86::disable_cache_slice;
use crate::x86::round_up_to_multiple_of_page_size;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::rc::Weak;
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::cmp::max;
use core::fmt::Debug;
use core::future::Future;
use core::marker::PhantomPinned;
use core::mem::size_of;
use core::mem::transmute;
use core::mem::MaybeUninit;
use core::ops::Range;
use core::pin::Pin;
use core::ptr::read_volatile;
use core::ptr::write_volatile;
use core::slice;
use core::sync::atomic::Ordering;
use core::task::Context;
use core::task::Poll;
use core::time::Duration;

pub struct XhcRegisters {
    cap_regs: Mmio<CapabilityRegisters>,
    op_regs: Mmio<OperationalRegisters>,
    rt_regs: Mmio<RuntimeRegisters>,
    doorbell_regs: Vec<Rc<Doorbell>>,
    pub portsc: PortSc,
}

#[derive(PartialEq, Eq, Clone)]
enum HostPortDriverState {
    NotConnected,
    ConnectedAndRunning(u8),
    ConnectedButFailed,
}

pub struct PciXhciDriver {}
impl PciXhciDriver {
    pub fn supports(pcicc: ClassCode, vdi: VendorDeviceId) -> bool {
        const VDI_LIST: [VendorDeviceId; 4] = [
            VendorDeviceId {
                vendor: 0x1b36,
                device: 0x000d,
            },
            VendorDeviceId {
                vendor: 0x8086,
                device: 0x31a8,
            },
            VendorDeviceId {
                vendor: 0x8086,
                device: 0x02ed,
            },
            VendorDeviceId {
                vendor: 0x8086,
                device: 0x4ded,
            },
        ];
        const PCICC_LIST: [ClassCode; 1] = [
            // [PCI Code and ID Assignment Spec 1.11] 1.13 Base Class 0Ch
            ClassCode {
                base_class: 0x0C,
                sub_class: 0x03,
                programming_interface: 0x30,
            },
        ];
        VDI_LIST.contains(&vdi) || PCICC_LIST.contains(&pcicc)
    }
    fn setup_xhc_registers(bar0: &BarMem64) -> Result<XhcRegisters> {
        let cap_regs =
            unsafe { Mmio::from_raw(bar0.addr() as *mut CapabilityRegisters) };
        if !cap_regs.as_ref().ac64_u64addr_capable() {
            return Err(
                "Only supports xHCI with AC64=1 (64bit address capable)",
            );
        }
        if cap_regs.as_ref().context_size_64() {
            // Note: QEMU has CSZ=0
            return Err(
                "Only supports xHCI with CSZ=0 (context data size is 32byte)",
            );
        }
        if cap_regs.as_ref().config_info_capable() {
            warn!("CIC=1 detected - maybe setting config info is needed")
        }
        let op_regs = unsafe {
            Mmio::from_raw(bar0.addr().add(cap_regs.as_ref().caplength())
                as *mut OperationalRegisters)
        };
        let rt_regs = unsafe {
            Mmio::from_raw(bar0.addr().add(cap_regs.as_ref().rtsoff())
                as *mut RuntimeRegisters)
        };
        let portsc = PortSc::new(bar0, cap_regs.as_ref());
        let num_slots = cap_regs.as_ref().num_of_device_slots();
        let mut doorbell_regs = Vec::new();
        let db_base = unsafe { bar0.addr().add(cap_regs.as_ref().dboff()) };
        for slot in 0..=num_slots {
            // SAFETY: db_base is pointing a non-null memory address for the
            // doorbells as given by the xHCI's capability register and slot
            // number is also valid (0 for xHC's command ring and 1..=num_slots
            // for each slots)
            unsafe { doorbell_regs.push(Rc::new(Doorbell::new(db_base, slot))) }
        }
        // number of doorbells will be 1 + num_slots since doorbell[] is for the
        // host controller.
        assert!(doorbell_regs.len() == 1 + num_slots);
        Ok(XhcRegisters {
            cap_regs,
            op_regs,
            rt_regs,
            portsc,
            doorbell_regs,
        })
    }
    pub fn attach(pci: &Pci, bdf: BusDeviceFunction) -> Result<()> {
        info!("Xhci found at: {bdf:?}");
        pci.disable_interrupt(bdf)?;
        pci.enable_bus_master(bdf)?;
        let bar0 = pci.try_bar0_mem64(bdf)?;
        bar0.disable_cache();
        let regs = Self::setup_xhc_registers(&bar0)?;
        let xhc = Controller::new(regs)?;
        spawn_global(Self::run(xhc));
        Ok(())
    }
    async fn run(xhc: Controller) -> Result<()> {
        info!(
            "xhci: cap_regs.MaxSlots = {}",
            xhc.regs.cap_regs.as_ref().num_of_device_slots()
        );
        info!(
            "xhci: op_regs.USBSTS = {}",
            xhc.regs.op_regs.as_ref().usbsts()
        );
        info!(
            "xhci: rt_regs.MFINDEX = {}",
            xhc.regs.rt_regs.as_ref().mfindex()
        );
        let xhc = Rc::new(xhc);
        {
            let xhc = xhc.clone();
            spawn_global(async move {
                loop {
                    xhc.primary_event_ring.lock().poll().await?;
                    yield_execution().await;
                }
            })
        }
        let mut host_port_driver_state: Vec<HostPortDriverState> = Vec::new();
        loop {
            if let Err(e) =
                PciXhciDriver::poll_ports(&xhc, &mut host_port_driver_state)
                    .await
            {
                info!("poll_ports failed: {e:?}")
            };
            sleep(Duration::from_millis(100)).await;
        }
    }
    async fn poll_ports(
        xhc: &Rc<Controller>,
        host_port_driver_state: &mut Vec<HostPortDriverState>,
    ) -> Result<()> {
        let mut new_port_connected = None;
        let port_range = xhc.regs.portsc.port_range();
        if port_range.end != host_port_driver_state.len() {
            host_port_driver_state
                .resize(port_range.end, HostPortDriverState::NotConnected);
        }
        for port in port_range {
            if let Some(e) = xhc.regs.portsc.get(port) {
                // Acknowledge any pending change bit, but drive detection
                // from the cached state vs. observed CCS so devices already
                // connected at boot (CCS=1, CSC=0 after BIOS hand-off) are
                // still picked up. [xHCI] 4.3 step 4.
                if e.csc() {
                    e.clear_csc();
                }
                let was_connected = !matches!(
                    host_port_driver_state[port],
                    HostPortDriverState::NotConnected
                );
                if e.ccs() && !was_connected {
                    info!("  {port:3}: Connected: {:#010X}", e.value());
                    new_port_connected = Some(port);
                    break;
                }
                if !e.ccs() && was_connected {
                    // Disconnect: reset the per-port state so a future
                    // re-plug is detected, and free any allocated slot.
                    // TODO: tear down running drivers properly.
                    let prev = core::mem::replace(
                        &mut host_port_driver_state[port],
                        HostPortDriverState::NotConnected,
                    );
                    if let HostPortDriverState::ConnectedAndRunning(slot) = prev
                    {
                        info!("  {port:3}: Disconnected (slot {slot})");
                        let _ = xhc
                            .send_command(GenericTrbEntry::cmd_disable_slot(
                                slot,
                            ))
                            .await;
                    } else {
                        info!("  {port:3}: Disconnected");
                    }
                }
            }
        }
        if let Some(port) = new_port_connected {
            host_port_driver_state[port] =
                HostPortDriverState::ConnectedButFailed;
            let slot = Self::handle_port_connect(xhc, port).await?;
            host_port_driver_state[port] =
                HostPortDriverState::ConnectedAndRunning(slot);
        }
        Ok(())
    }
    async fn handle_port_connect(
        xhc: &Rc<Controller>,
        port: usize,
    ) -> Result<u8> {
        let slot = Self::init_port(xhc, port).await?;
        let mut ctrl_ep_ring = with_timeout(
            Duration::from_secs(1),
            Self::address_device(xhc, port, slot),
        )
        .await
        .or(Err("address_device failed"))?;
        // [usb_2_0] 5.5.3: read only the first 8 bytes of the device
        // descriptor first to learn bMaxPacketSize0, then update the EP0
        // context for FullSpeed devices before reading the full descriptor.
        let portsc = xhc.regs.portsc.get(port).ok_or("invalid portsc")?;
        let speed = portsc.port_speed();
        info!("slot={slot} port={port}: speed={speed:?}");
        if speed == UsbMode::FullSpeed {
            let mps = with_timeout(
                Duration::from_secs(1),
                usb::request_device_descriptor_first_8_bytes(
                    xhc,
                    slot,
                    &mut ctrl_ep_ring,
                ),
            )
            .await
            .or(Err("request_device_descriptor (first 8 bytes) failed"))?;
            info!("port {port}: updating max packet size to {mps}");
            Self::update_ctrl_ep_max_packet_size(
                xhc,
                slot,
                mps as u16,
                &ctrl_ep_ring,
            )
            .await?;
        }
        let device_descriptor = with_timeout(
            Duration::from_secs(1),
            usb::request_device_descriptor(xhc, slot, &mut ctrl_ep_ring),
        )
        .await
        .or(Err("request_device_descriptor failed"))?;

        let vid = device_descriptor.vendor_id;
        let pid = device_descriptor.product_id;
        info!(
            "xhci: device detected: vid:pid = {vid:#06X}:{pid:#06X}, \
            class/sub/prot = {:#04X}:{:#04X}:{:#04X}",
            device_descriptor.device_class,
            device_descriptor.device_subclass,
            device_descriptor.device_protocol
        );
        let mut strings = usb::StringDescriptorReader::default();
        let vendor = with_timeout(
            Duration::from_secs(1),
            strings.read(
                xhc,
                slot,
                &mut ctrl_ep_ring,
                device_descriptor.manufacturer_idx,
            ),
        )
        .await?;
        let product = with_timeout(
            Duration::from_secs(1),
            strings.read(
                xhc,
                slot,
                &mut ctrl_ep_ring,
                device_descriptor.product_idx,
            ),
        )
        .await?;
        let serial = with_timeout(
            Duration::from_secs(1),
            strings.read(
                xhc,
                slot,
                &mut ctrl_ep_ring,
                device_descriptor.serial_idx,
            ),
        )
        .await?;
        info!("xhci: v/p/s = {vendor:?}/{product:?}/{serial:?}");
        let mut descriptors = Vec::new();
        for i in 0..device_descriptor.num_of_config {
            let mut d = with_timeout(
                Duration::from_secs(1),
                usb::request_config_descriptor_and_rest(
                    xhc,
                    slot,
                    &mut ctrl_ep_ring,
                    i,
                ),
            )
            .await?;
            descriptors.append(&mut d);
        }
        if let Err(e) = Self::start_device_driver(
            xhc.clone(),
            port,
            slot,
            ctrl_ep_ring,
            device_descriptor,
            descriptors,
        ) {
            warn!("Failed to start USB device driver: {e:?}");
            // Release the slot so it can be reused on the next connect.
            let _ = xhc
                .send_command(GenericTrbEntry::cmd_disable_slot(slot))
                .await;
            return Err(e);
        }
        Ok(slot)
    }
    fn start_device_driver(
        xhc: Rc<Controller>,
        port: usize,
        slot: u8,
        ctrl_ep_ring: TransferRing,
        device_descriptor: UsbDeviceDescriptor,
        descriptors: Vec<UsbDescriptor>,
    ) -> Result<()> {
        let drivers: Vec<Box<dyn UsbDeviceDriver>> = vec![
            Box::new(UsbKeyboardDriver),
            Box::new(UsbTabletDriver),
            Box::new(UsbNcmDriver),
        ];
        for d in drivers {
            if d.is_compatible(&descriptors, &device_descriptor) {
                d.start(
                    xhc,
                    port,
                    slot,
                    ctrl_ep_ring,
                    descriptors,
                    &device_descriptor,
                );
                return Ok(());
            }
        }
        Err("xhci: No available drivers found")
    }
    async fn init_port(xhc: &Rc<Controller>, port: usize) -> Result<u8> {
        let portsc = xhc.regs.portsc.get(port).ok_or("invalid portsc")?;
        portsc.reset_port().await;
        portsc
            .is_enabled()
            .then_some(())
            .ok_or("port is not enabled")?;
        info!("port {port} is succesfully enabled");
        let slot = with_timeout(
            Duration::from_secs(1),
            xhc.send_command(GenericTrbEntry::cmd_enable_slot()),
        )
        .await?
        .slot_id();
        let output_context = OutputContext::default();
        xhc.set_output_context_for_slot(slot, output_context);
        Ok(slot)
    }
    async fn address_device(
        xhc: &Rc<Controller>,
        port: usize,
        slot: u8,
    ) -> Result<TransferRing> {
        // Setup an input context and send AddressDevice command.
        // 4.3.3 Device Slot Initialization
        let mut input_ctrl_ctx = InputControlContext::default();
        input_ctrl_ctx.add_context(0)?;
        input_ctrl_ctx.add_context(1)?;
        let mut input_context = InputContext::default();
        input_context.set_input_ctrl_ctx(input_ctrl_ctx);
        // 3. Initialize the Input Slot Context data structure (6.2.2)
        input_context.set_root_hub_port_number(port)?;
        input_context.set_last_valid_dci(1)?;
        // 4. Initialize the Transfer Ring for the Default Control Endpoint
        // 5. Initialize the Input default control Endpoint 0 Context (6.2.3)
        let portsc = xhc.regs.portsc.get(port).ok_or("PORTSC was invalid")?;
        input_context.set_port_speed(portsc.port_speed())?;
        let ctrl_ep_ring = TransferRing::default();
        input_context.set_ep_ctx(
            1,
            EndpointContext::new_control_endpoint(
                portsc.max_packet_size()?,
                ctrl_ep_ring.ring_phys_addr(),
            )?,
        );
        // 8. Issue an Address Device Command for the Device Slot
        let input_context = IoBox::new(input_context);
        let cmd = GenericTrbEntry::cmd_address_device(&input_context, slot);
        xhc.send_command(cmd).await?.cmd_result_ok()?;
        Ok(ctrl_ep_ring)
    }
    async fn update_ctrl_ep_max_packet_size(
        xhc: &Rc<Controller>,
        slot: u8,
        new_max_packet_size: u16,
        ctrl_ep_ring: &TransferRing,
    ) -> Result<()> {
        let mut input_context = InputContext::default();
        {
            let mut input_ctrl_ctx = InputControlContext::default();
            input_ctrl_ctx.add_context(1)?;
            input_context.set_input_ctrl_ctx(input_ctrl_ctx);
        }
        // 4. Initialize the Transfer Ring for the Default Control Endpoint
        // 5. Initialize the Input default control Endpoint 0 Context (6.2.3)
        input_context.set_ep_ctx(
            1,
            EndpointContext::new_control_endpoint(
                new_max_packet_size,
                ctrl_ep_ring.ring_phys_addr(),
            )?,
        );
        // 8. Issue an Address Device Command for the Device Slot
        let input_context = IoBox::new(input_context);
        let cmd = GenericTrbEntry::cmd_evaluate_context(&input_context, slot);
        xhc.send_command(cmd).await?.cmd_result_ok()?;
        Ok(())
    }
}

#[cfg(test)]
mod supported_device_tests {
    use super::*;

    #[test_case]
    fn xhc_of_any_vendor_is_supported_by_its_class_code() {
        let unknown = VendorDeviceId {
            vendor: 0xffff,
            device: 0xffff,
        };
        let xhc = ClassCode {
            base_class: 0x0C,
            sub_class: 0x03,
            programming_interface: 0x30,
        };
        // A USB host controller with another programming interface
        let not_xhc = ClassCode {
            programming_interface: 0x20,
            ..xhc
        };
        assert!(PciXhciDriver::supports(xhc, unknown));
        assert!(!PciXhciDriver::supports(not_xhc, unknown));
        assert!(!PciXhciDriver::supports(ClassCode::default(), unknown));
    }
}

#[repr(C)]
struct CapabilityRegisters {
    caplength: Volatile<u8>,
    reserved: Volatile<u8>,
    version: Volatile<u16>,
    hcsparams1: Volatile<u32>,
    hcsparams2: Volatile<u32>,
    hcsparams3: Volatile<u32>,
    hccparams1: Volatile<u32>,
    dboff: Volatile<u32>,
    rtsoff: Volatile<u32>,
    hccparams2: Volatile<u32>,
}
const _: () = assert!(size_of::<CapabilityRegisters>() == 0x20);
impl CapabilityRegisters {
    fn caplength(&self) -> usize {
        self.caplength.read() as usize
    }
    fn rtsoff(&self) -> usize {
        self.rtsoff.read() as usize
    }
    fn num_of_device_slots(&self) -> usize {
        extract_bits(self.hcsparams1.read(), 0, 8) as usize
    }
    fn num_scratchpad_bufs(&self) -> usize {
        (extract_bits(self.hcsparams2.read(), 21, 5) << 5
            | extract_bits(self.hcsparams2.read(), 27, 5)) as usize
    }
    fn num_of_ports(&self) -> usize {
        extract_bits(self.hcsparams1.read(), 24, 8) as usize
    }
    pub fn dboff(&self) -> usize {
        self.dboff.read() as usize
    }
    fn ac64_u64addr_capable(&self) -> bool {
        (self.hccparams1.read() & 1) != 0
    }
    fn context_size_64(&self) -> bool {
        (self.hccparams1.read() & 0b100) != 0
    }
    fn config_info_capable(&self) -> bool {
        (self.hccparams2.read() & 0b100000) != 0
    }
}

#[cfg(test)]
mod capability_registers_tests {
    use super::*;

    fn cap_regs(hccparams1: u32, hccparams2: u32) -> CapabilityRegisters {
        CapabilityRegisters {
            caplength: Volatile::new(0x20),
            reserved: Volatile::new(0),
            version: Volatile::new(0x0100),
            hcsparams1: Volatile::new(0),
            hcsparams2: Volatile::new(0),
            hcsparams3: Volatile::new(0),
            hccparams1: Volatile::new(hccparams1),
            dboff: Volatile::new(0),
            rtsoff: Volatile::new(0),
            hccparams2: Volatile::new(hccparams2),
        }
    }

    #[test_case]
    fn capability_flags_come_from_hccparams() {
        // [xhci_1_2] Table 5-13: AC64 is the bit 0, CSZ is the bit 2
        let regs = cap_regs(0b001, 0);
        assert!(regs.ac64_u64addr_capable());
        assert!(!regs.context_size_64());
        let regs = cap_regs(0b100, 0);
        assert!(!regs.ac64_u64addr_capable());
        assert!(regs.context_size_64());
        // [xhci_1_2] Table 5-16: CIC is the bit 5
        assert!(!regs.config_info_capable());
        assert!(cap_regs(0, 1 << 5).config_info_capable());
    }
}

// [xhci_1_2] p.31
// The Device Context Base Address Array contains 256 Entries
// and supports up to 255 USB devices or hubs
// [xhci_1_2] p.59
// the first entry (SlotID = '0') in the Device Context Base
// Address Array is utilized by the xHCI Scratchpad mechanism.
#[repr(C, align(64))]
struct RawDeviceContextBaseAddressArray {
    scratchpad_table_ptr: *const *const u8,
    context: [*const OutputContext; 255],
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<*const OutputContext>() == 8);
const _: () = assert!(size_of::<RawDeviceContextBaseAddressArray>() == 2048);
impl RawDeviceContextBaseAddressArray {
    fn new() -> Self {
        unsafe { MaybeUninit::zeroed().assume_init() }
    }
}

#[repr(C)]
struct OperationalRegisters {
    usbcmd: Volatile<u32>,
    usbsts: Volatile<u32>,
    pagesize: Volatile<u32>,
    rsvdz1: [u32; 2],
    dnctrl: Volatile<u32>,
    crcr: Volatile<u64>,
    rsvdz2: [u64; 2],
    dcbaap: Volatile<*const RawDeviceContextBaseAddressArray>,
    config: Volatile<u64>,
}
const _: () = assert!(size_of::<OperationalRegisters>() == 0x40);
impl OperationalRegisters {
    const STATUS_HC_HALTED: u32 = 0b0001;
    const CMD_RUN_STOP: u32 = 0b0001;
    const CMD_HC_RESET: u32 = 0b0010;
    fn usbsts(&self) -> u32 {
        self.usbsts.read()
    }
    fn page_size(&self) -> Result<usize> {
        let page_size_bits = self.pagesize.read() & 0xFFFF;
        // bit[n] of page_size_bits is set => PAGE_SIZE will be 2^(n+12).
        if page_size_bits.count_ones() != 1 {
            return Err("PAGE_SIZE has multiple bits set");
        }
        let page_size_shift = page_size_bits.trailing_zeros();
        Ok(1 << (page_size_shift + 12))
    }
    fn reset_xhc(&mut self) {
        self.clear_command_bits(Self::CMD_RUN_STOP);
        while self.usbsts.read() & Self::STATUS_HC_HALTED == 0 {
            busy_loop_hint();
        }
        self.set_command_bits(Self::CMD_HC_RESET);
        while self.usbcmd.read() & Self::CMD_HC_RESET != 0 {
            busy_loop_hint();
        }
    }
    fn start_xhc(&mut self) {
        self.set_command_bits(Self::CMD_RUN_STOP);
        while self.usbsts() & Self::STATUS_HC_HALTED != 0 {
            busy_loop_hint();
        }
    }
    fn set_cmd_ring_ctrl(&mut self, ring: &TransferRing) {
        self.crcr.write(
            ring.ring_phys_addr() | 1, /* Consumer Ring Cycle State */
        )
    }
    fn set_dcbaa_ptr(
        &mut self,
        dcbaa: &mut DeviceContextBaseAddressArray,
    ) -> Result<()> {
        self.dcbaap.write(dcbaa.inner_mut_ptr());
        Ok(())
    }
    fn set_num_device_slots(&mut self, num: usize) -> Result<()> {
        let c = self.config.read();
        let c = c & !0xFF;
        let c = c | num as u64;
        self.config.write(c);
        Ok(())
    }
    fn set_command_bits(&mut self, bits: u32) {
        self.usbcmd.write(self.usbcmd.read() | bits)
    }
    fn clear_command_bits(&mut self, bits: u32) {
        self.usbcmd.write(self.usbcmd.read() & !bits)
    }
}

#[repr(C)]
struct InterrupterRegisterSet {
    management: u32,
    moderation: u32,
    erst_size: u32,
    rsvdp: u32,
    erst_base: u64,
    erdp: u64,
}
const _: () = assert!(size_of::<InterrupterRegisterSet>() == 0x20);

#[repr(C)]
struct RuntimeRegisters {
    mfindex: Volatile<u32>,
    rsvdz: [u32; 7],
    irs: [InterrupterRegisterSet; 1024],
}
const _: () = assert!(size_of::<RuntimeRegisters>() == 0x8020);
impl RuntimeRegisters {
    fn mfindex(&self) -> u32 {
        self.mfindex.read()
    }
    fn init_irs(&mut self, index: usize, ring: &mut EventRing) -> Result<()> {
        let irs = self.irs.get_mut(index).ok_or("Index out of range")?;
        irs.erst_size = 1;
        irs.erdp = ring.ring_phys_addr();
        irs.erst_base = ring.erst_phys_addr();
        irs.management = 0;
        ring.set_erdp(&mut irs.erdp as *mut u64);
        Ok(())
    }
}

struct ScratchpadBuffers {
    table: *const *const u8,
}
impl ScratchpadBuffers {
    fn alloc(
        cap_regs: &CapabilityRegisters,
        op_regs: &OperationalRegisters,
    ) -> Result<Self> {
        let page_size = op_regs.page_size()?;
        info!("xhci: page_size = {page_size}");
        let num_scratchpad_bufs = cap_regs.num_scratchpad_bufs();
        info!("xhci: original num_scratchpad_bufs = {num_scratchpad_bufs}");
        let num_scratchpad_bufs = max(cap_regs.num_scratchpad_bufs(), 1);
        info!("xhci: adjusted num_scratchpad_bufs = {num_scratchpad_bufs}");
        let list_byte_size = round_up_to_multiple_of_page_size(
            size_of::<*const u8>() * num_scratchpad_bufs,
        )
        .ok_or("Failed to calc list_byte_size")?;
        let table = Layout::from_size_align(list_byte_size, page_size)
            .or(Err("Invalid layout"))
            .and_then(|layout| ALLOCATOR.alloc_with_options(layout))
            .or(Err("could not allocate scratchpad buffer table"))?;
        let table = table as *mut *const u8;
        info!("allocated addr: {table:#p}");
        {
            let table = unsafe {
                slice::from_raw_parts_mut(table, num_scratchpad_bufs)
            };
            disable_cache_slice(table);
            for sb in table.iter_mut() {
                let ptr = ALLOCATOR
                    .alloc_with_options(
                        Layout::from_size_align(page_size, page_size).map_err(
                            |_| "could not allocated a scratchpad buffer",
                        )?,
                    )
                    .or(Err("Failed to alloc scratchpad buffer"))?;
                let buf = unsafe { slice::from_raw_parts_mut(ptr, page_size) };
                disable_cache_slice(buf);
                buf.fill(0);
                *sb = buf.as_ptr();
                assert_eq!(buf.as_ptr(), ptr)
            }
        }
        Ok(Self { table })
    }
}

#[derive(Debug)]
pub enum EndpointState {
    Disabled,
    Running,
    Halted,
    Stopped,
    Error,
    Invalid(u32),
}
impl From<u32> for EndpointState {
    fn from(value: u32) -> Self {
        match value {
            0 => Self::Disabled,
            1 => Self::Running,
            2 => Self::Halted,
            3 => Self::Stopped,
            4 => Self::Error,
            e => Self::Invalid(e),
        }
    }
}

#[repr(C, align(32))]
#[derive(Default, Clone)]
pub struct EndpointContext {
    data: [Volatile<u32>; 2],
    tr_dequeue_ptr: Volatile<u64>,
    average_trb_length: Volatile<u16>,
    max_esit_payload_low: Volatile<u16>,
    _reserved: [u32; 3],
}
const _: () = assert!(size_of::<EndpointContext>() == 0x20);
impl Debug for EndpointContext {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "EPCtx {{ deq_ptr: {:#018X}, avg_trb_sz: {}, interval: {} }}",
            self.tr_dequeue_ptr.read(),
            self.average_trb_length.read(),
            self.interval(),
        )
    }
}
impl EndpointContext {
    fn new() -> Self {
        unsafe { MaybeUninit::zeroed().assume_init() }
    }
    fn new_control_endpoint(
        max_packet_size: u16,
        tr_dequeue_ptr: u64,
    ) -> Result<Self> {
        let mut ep = Self::new();
        ep.set_ep_type(EndpointType::Control)?;
        ep.set_dequeue_cycle_state(true)?;
        ep.set_error_count(3)?;
        ep.set_max_packet_size(max_packet_size)?;
        ep.set_ring_dequeue_pointer(tr_dequeue_ptr)?;
        ep.average_trb_length.write(8);
        // 6.2.3: Software shall set Average TRB Length to ‘8’
        // for control endpoints.
        Ok(ep)
    }
    pub fn new_interrupt_in_endpoint(
        max_packet_size: u16,
        tr_dequeue_ptr: u64,
        interval: u8,
    ) -> Result<Self> {
        // xhci: 4.8.2.4
        let mut ep = Self::new();
        ep.set_ep_type(EndpointType::InterruptIn)?;
        ep.set_dequeue_cycle_state(true)?;
        ep.set_error_count(3)?;
        ep.set_max_packet_size(max_packet_size)?;
        ep.max_esit_payload_low.write(0);
        // xhci: 4.14.2 says max allowed ESIT payload size is:
        //   64 B  for FS Interrupt
        //   1  KB for FS Isoch
        //   3  KB for HS Interrupt
        //   3  KB for HS Isoch
        //   3  KB for SS Interrupt
        //  48  KB for SS Isoch

        // xhci: 6.2.3.6

        ep.set_interval(interval);
        ep.set_ring_dequeue_pointer(tr_dequeue_ptr)?;
        ep.average_trb_length.write(1);
        info!("New EndpointContext created: {ep:?}");
        Ok(ep)
    }
    pub fn new_bulk_in_endpoint(
        max_packet_size: u16,
        tr_dequeue_ptr: u64,
    ) -> Result<Self> {
        let mut ep = Self::new();
        ep.set_ep_type(EndpointType::BulkIn)?;
        ep.set_dequeue_cycle_state(true)?;
        ep.set_error_count(3)?;
        ep.set_max_packet_size(max_packet_size)?;
        //ep.set_max_burst_size(max_packet_size);
        ep.set_ring_dequeue_pointer(tr_dequeue_ptr)?;
        ep.average_trb_length.write(max_packet_size);
        Ok(ep)
    }
    pub fn new_bulk_out_endpoint(
        max_packet_size: u16,
        tr_dequeue_ptr: u64,
    ) -> Result<Self> {
        let mut ep = Self::new();
        ep.set_ep_type(EndpointType::BulkOut)?;
        ep.set_dequeue_cycle_state(true)?;
        ep.set_error_count(3)?;
        ep.set_max_packet_size(max_packet_size)?;
        ep.set_ring_dequeue_pointer(tr_dequeue_ptr)?;
        ep.average_trb_length.write(max_packet_size);
        Ok(ep)
    }
    fn set_ring_dequeue_pointer(&mut self, tr_dequeue_ptr: u64) -> Result<()> {
        self.tr_dequeue_ptr.write_bits(4, 60, tr_dequeue_ptr >> 4)
    }
    pub fn max_packet_size(&self) -> u32 {
        extract_bits(self.data[1].read(), 16, 16)
    }
    fn set_max_packet_size(&mut self, max_packet_size: u16) -> Result<()> {
        self.data[1].write_bits(16, 16, max_packet_size as u32)
    }
    pub fn max_esit_payload(&self) -> usize {
        (self.max_esit_payload_low.read() as usize)
            | ((self.data[0].read_bits(24, 8) as usize) << 16)
    }
    fn set_error_count(&mut self, error_count: u32) -> Result<()> {
        if error_count & !0b11 == 0 {
            let mut d = self.data[1].read();
            d &= !(0b11 << 1);
            d |= error_count << 1;
            self.data[1].write(d);
            Ok(())
        } else {
            Err("invalid error_count")
        }
    }
    pub fn error_count(&self) -> u32 {
        self.data[1].read_bits(1, 2)
    }
    fn set_dequeue_cycle_state(&mut self, dcs: bool) -> Result<()> {
        self.tr_dequeue_ptr.write_bits(0, 1, dcs.into())
    }
    fn set_ep_type(&mut self, ep_type: EndpointType) -> Result<()> {
        let raw_ep_type = ep_type as u32;
        if raw_ep_type < 8 {
            let mut d = self.data[1].read();
            d &= !(0b111 << 3);
            d |= raw_ep_type << 3;
            self.data[1].write(d);
            Ok(())
        } else {
            Err("Invalid ep_type")
        }
    }
    pub fn ep_type(&self) -> Result<EndpointType> {
        self.data[1].read_bits(3, 3).try_into()
    }
    fn set_interval(&mut self, interval: u8) {
        // [xhci_1_2] 6.2.3.6
        // 0  =  125 us
        // 1  =  250 us
        // 2  =  500 us
        // 3  = 1000 us = 1 ms
        // 4            = 2 ms
        // 5            = 4 ms
        // 6            = 8 ms
        // 7            = 16 ms
        // 8            = 32 ms
        // 9            = 64 ms
        // 10           = 128 ms
        // 11           = 256 ms
        // 12           = 512 ms
        // 13           = 1024 ms
        // 14           = 2048 ms
        // 15           = 4096 ms
        let mut d = self.data[0].read();
        d &= !(0xff << 16);
        d |= (interval as u32) << 16;
        self.data[0].write(d);
    }
    fn interval(&self) -> u8 {
        let d = self.data[0].read();
        ((d >> 16) & 0xff) as u8
    }
    pub fn ep_state(&self) -> EndpointState {
        EndpointState::from(extract_bits(self.data[0].read(), 0, 3))
    }
    pub fn tr_dequeue_ptr(&self) -> u64 {
        self.tr_dequeue_ptr.read()
    }
}
#[cfg(test)]
mod endpoint_context_tests {
    use super::*;
    use alloc::format;

    #[test_case]
    fn control_endpoint_context_reads_back() {
        let ep = EndpointContext::new_control_endpoint(64, 0x1000).unwrap();
        assert_eq!(ep.ep_type(), Ok(EndpointType::Control));
        assert_eq!(ep.max_packet_size(), 64);
        assert_eq!(ep.error_count(), 3);
        // The bit 0 is the Dequeue Cycle State
        assert_eq!(ep.tr_dequeue_ptr(), 0x1001);
        // The xHC sets the state in the output context, not here
        assert!(matches!(ep.ep_state(), EndpointState::Disabled));
        assert_eq!(ep.max_esit_payload(), 0);
    }
    #[test_case]
    fn interrupt_in_endpoint_context_reads_back() {
        let ep =
            EndpointContext::new_interrupt_in_endpoint(8, 0x2000, 6).unwrap();
        assert_eq!(ep.ep_type(), Ok(EndpointType::InterruptIn));
        assert_eq!(ep.max_packet_size(), 8);
        assert_eq!(ep.error_count(), 3);
        assert_eq!(ep.tr_dequeue_ptr(), 0x2001);
        // [xhci_1_2] Table 6-9: Interval is in the bits 23:16
        assert_eq!(ep.data[0].read_bits(16, 8), 6);
    }
    #[test_case]
    fn bulk_in_endpoint_context_reads_back() {
        let ep = EndpointContext::new_bulk_in_endpoint(512, 0x3000).unwrap();
        assert_eq!(ep.ep_type(), Ok(EndpointType::BulkIn));
        assert_eq!(ep.max_packet_size(), 512);
        assert_eq!(ep.error_count(), 3);
        assert_eq!(ep.tr_dequeue_ptr(), 0x3001);
    }
    #[test_case]
    fn debug_shows_dequeue_pointer_trb_length_and_interval() {
        let ep =
            EndpointContext::new_interrupt_in_endpoint(8, 0x2000, 6).unwrap();
        assert_eq!(
            format!("{ep:?}"),
            "EPCtx { deq_ptr: 0x0000000000002001, avg_trb_sz: 1, interval: 6 }"
        );
    }
    #[test_case]
    fn bulk_out_endpoint_context_reads_back() {
        let ep = EndpointContext::new_bulk_out_endpoint(1024, 0x4000).unwrap();
        assert_eq!(ep.ep_type(), Ok(EndpointType::BulkOut));
        assert_eq!(ep.max_packet_size(), 1024);
        assert_eq!(ep.error_count(), 3);
        assert_eq!(ep.tr_dequeue_ptr(), 0x4001);
    }
}

#[derive(Debug)]
pub enum SlotState {
    DisabledOrEnabled,
    Default,
    Addressed,
    Configured,
    Invalid(u32),
}
impl From<u32> for SlotState {
    fn from(value: u32) -> Self {
        match value {
            0 => Self::DisabledOrEnabled,
            1 => Self::Default,
            2 => Self::Addressed,
            3 => Self::Configured,
            e => Self::Invalid(e),
        }
    }
}

#[repr(C)]
#[derive(Default, Clone)]
pub struct SlotContext {
    slot_ctx: [u32; 8],
}
impl SlotContext {
    fn set_port_speed(&mut self, mode: UsbMode) -> Result<()> {
        if mode.psi() < 16u32 {
            self.slot_ctx[0] &= !(0xF << 20);
            self.slot_ctx[0] |= (mode.psi()) << 20;
            Ok(())
        } else {
            Err("psi out of range")
        }
    }
    fn set_last_valid_dci(&mut self, dci: usize) -> Result<()> {
        // - 6.2.2:
        // ...the index (dci) of the last valid Endpoint Context
        // This field indicates the size of the Device Context structure.
        // For example, ((Context Entries+1) * 32 bytes) = Total bytes for this
        // structure.
        // - 6.2.2.2:
        // A 'valid' Input Slot Context for a Configure Endpoint Command
        // requires the Context Entries field to be initialized to
        // the index of the last valid Endpoint Context that is
        // defined by the target configuration
        if dci <= 31 {
            self.slot_ctx[0] &= !(0b11111 << 27);
            self.slot_ctx[0] |= (dci as u32) << 27;
            Ok(())
        } else {
            Err("num_ep_ctx out of range")
        }
    }
    fn set_root_hub_port_number(&mut self, port: usize) -> Result<()> {
        if 0 < port && port < 256 {
            self.slot_ctx[1] &= !(0xFF << 16);
            self.slot_ctx[1] |= (port as u32) << 16;
            Ok(())
        } else {
            Err("port out of range")
        }
    }
    pub fn context_entries(&self) -> u32 {
        self.slot_ctx[0] >> 27
    }
    pub fn slot_ctx(&self) -> [u32; 8] {
        self.slot_ctx
    }
    pub fn slot_state(&self) -> SlotState {
        SlotState::from(self.slot_ctx[3] >> 27)
    }
}
#[cfg(test)]
mod slot_context_tests {
    use super::*;

    #[test_case]
    fn slot_context_reads_back() {
        let mut slot = SlotContext::default();
        slot.set_port_speed(UsbMode::HighSpeed).unwrap();
        slot.set_root_hub_port_number(5).unwrap();
        slot.set_last_valid_dci(3).unwrap();
        // [xhci_1_2] Table 6-4, 6-5: Speed is in the bits 23:20 and
        // Context Entries in the bits 31:27 of the first word, Root Hub
        // Port Number in the bits 23:16 of the second word
        assert_eq!(slot.slot_ctx()[0], (3 << 27) | (3 << 20));
        assert_eq!(slot.slot_ctx()[1], 5 << 16);
        assert_eq!(slot.context_entries(), 3);
        // The xHC sets the state in the output context, not here
        assert!(matches!(slot.slot_state(), SlotState::DisabledOrEnabled));
        assert!(slot.set_last_valid_dci(32).is_err());
        assert!(slot.set_root_hub_port_number(0).is_err());
    }
}

#[repr(C, align(32))]
#[derive(Default, Clone)]
pub struct DeviceContext {
    slot_ctx: SlotContext,                 // dci = 0
    ep_ctx: [EndpointContext; 2 * 15 + 1], // dci = 1..=31
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<DeviceContext>() == 0x400);
impl DeviceContext {
    pub fn slot_ctx(&self) -> &SlotContext {
        &self.slot_ctx
    }
    pub fn ep_ctx(&self, dci: usize) -> Result<&EndpointContext> {
        self.ep_ctx.get(dci - 1).ok_or("dci out of range")
    }
}

#[repr(C, align(4096))]
#[derive(Default, Clone)]
pub struct OutputContext {
    pub device_ctx: DeviceContext,
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<OutputContext>() <= 4096);

struct DeviceContextBaseAddressArray {
    inner: IoBox<RawDeviceContextBaseAddressArray>,
    // NB: the index of context is [slot - 1], not slot.
    context: [IoBox<OutputContext>; 255],
    _scratchpad_buffers: ScratchpadBuffers,
}
impl DeviceContextBaseAddressArray {
    fn new(scratchpad_buffers: ScratchpadBuffers) -> Self {
        // c.f. https://doc.rust-lang.org/core/mem/union.MaybeUninit.html
        let context: [IoBox<OutputContext>; 255] = {
            const UNINIT_VAL: MaybeUninit<IoBox<OutputContext>> =
                MaybeUninit::uninit();
            let mut context = [UNINIT_VAL; 255];
            for output_context in context.iter_mut() {
                output_context.write(IoBox::new(OutputContext::default()));
            }
            // SAFETY: MaybeUninit is transparent and all the element of context
            // is properly set here so this bytes can be interpreted as a valid
            // slice of its object.
            unsafe { core::mem::transmute(context) }
        };

        let mut inner = RawDeviceContextBaseAddressArray::new();

        inner.scratchpad_table_ptr = scratchpad_buffers.table;
        for (i, output_context) in context.iter().enumerate() {
            inner.context[i] = output_context.as_ref() as *const OutputContext
        }
        let inner = IoBox::new(inner);

        Self {
            inner,
            context,
            _scratchpad_buffers: scratchpad_buffers,
        }
    }
    fn inner_mut_ptr(&mut self) -> *const RawDeviceContextBaseAddressArray {
        self.inner.as_ref() as *const RawDeviceContextBaseAddressArray
    }
    fn set_output_context(&mut self, slot: u8, output_context: OutputContext) {
        let ctx_idx = slot as usize - 1;
        unsafe {
            *self.context[ctx_idx].get_unchecked_mut() = output_context;
        }
    }
    fn output_context(&mut self, slot: u8) -> Result<OutputContext> {
        let ctx_idx = slot as usize - 1;
        self.context
            .get(ctx_idx)
            .ok_or("Output Context index out of range")
            .map(|e| e.as_ref().clone())
    }
}

pub struct Controller {
    pub regs: XhcRegisters,
    device_context_base_array: Mutex<DeviceContextBaseAddressArray>,
    pub primary_event_ring: Mutex<EventRing>,
    command_ring: Mutex<TransferRing>,
}
impl Controller {
    fn new(mut regs: XhcRegisters) -> Result<Self> {
        unsafe {
            regs.op_regs.get_unchecked_mut().reset_xhc();
        }
        let scratchpad_buffers = ScratchpadBuffers::alloc(
            regs.cap_regs.as_ref(),
            regs.op_regs.as_ref(),
        )?;
        let device_context_base_array =
            DeviceContextBaseAddressArray::new(scratchpad_buffers);
        let device_context_base_array = Mutex::new(device_context_base_array);
        let primary_event_ring = Mutex::new(EventRing::new()?);
        let command_ring = Mutex::new(TransferRing::default());
        let mut xhc = Self {
            regs,
            device_context_base_array,
            primary_event_ring,
            command_ring,
        };
        xhc.init_primary_event_ring()?;
        xhc.init_slots_and_contexts()?;
        xhc.init_command_ring();
        info!("Starting xHC...");
        unsafe { xhc.regs.op_regs.get_unchecked_mut() }.start_xhc();
        info!("xHC started running!");
        Ok(xhc)
    }
    fn init_primary_event_ring(&mut self) -> Result<()> {
        let eq = &mut self.primary_event_ring;
        unsafe { self.regs.rt_regs.get_unchecked_mut() }
            .init_irs(0, &mut eq.lock())
    }
    fn init_command_ring(&mut self) {
        unsafe { self.regs.op_regs.get_unchecked_mut() }
            .set_cmd_ring_ctrl(&self.command_ring.lock());
    }
    fn init_slots_and_contexts(&mut self) -> Result<()> {
        let num_slots = self.regs.cap_regs.as_ref().num_of_device_slots();
        unsafe { self.regs.op_regs.get_unchecked_mut() }
            .set_num_device_slots(num_slots)?;
        unsafe { self.regs.op_regs.get_unchecked_mut() }
            .set_dcbaa_ptr(&mut self.device_context_base_array.lock())
    }
    pub async fn send_command(
        &self,
        cmd: GenericTrbEntry,
    ) -> Result<GenericTrbEntry> {
        let cmd_ptr = self.command_ring.lock().push(cmd)?;
        self.notify_xhc();
        EventFuture::new_for_trb(&self.primary_event_ring, cmd_ptr).await
    }
    fn notify_xhc(&self) {
        core::sync::atomic::fence(Ordering::SeqCst);
        self.regs.doorbell_regs[0].notify(0, 0);
    }
    pub fn notify_ep(&self, slot: u8, dci: usize) -> Result<()> {
        let db = self
            .regs
            .doorbell_regs
            .get(slot as usize)
            .ok_or("invalid slot")?;
        let dci = u8::try_from(dci).or(Err("invalid dci"))?;
        core::sync::atomic::fence(Ordering::SeqCst);
        db.notify(dci, 0);
        Ok(())
    }
    fn set_output_context_for_slot(
        &self,
        slot: u8,
        output_context: OutputContext,
    ) {
        self.device_context_base_array
            .lock()
            .set_output_context(slot, output_context);
    }
    pub fn output_context_for_slot(&self, slot: u8) -> Result<OutputContext> {
        self.device_context_base_array.lock().output_context(slot)
    }
    /// returns actually transferred size
    pub async fn request_set_report_bytes(
        &self,
        slot: u8,
        ep_ring: &mut TransferRing,
        dci: usize,
        buf: &mut Pin<Box<[u8]>>,
        interface_number: u8,
        report_type: u16,
    ) -> Result<usize> {
        // [hid_1_11] 7.2.2 Set_Report Request
        let setup_trb = SetupStageTrb::new(
            0b00100001,
            0x09, /* SET_REPORT */
            // report type:
            // 1: Input
            // 2: Output
            // 3: Feature
            report_type << 8, /* ReportType | ReportID=0 */
            interface_number as u16,
            buf.len() as u16,
        );
        let data_trb = DataStageTrb::new_out(buf);
        let status_trb = StatusStageTrb::new_in();

        ep_ring.push(setup_trb.into())?;
        let data_trb_addr = ep_ring.push(data_trb.into())?;
        let status_trb_addr = ep_ring.push(status_trb.into())?;
        // Both events can be in the ring by the time this task runs
        // again, and an event that no task waits for is thrown away.
        // So start to wait for both before the xHC is told to go.
        let data_future =
            EventFuture::new_for_trb(&self.primary_event_ring, data_trb_addr);
        let status_future =
            EventFuture::new_for_trb(&self.primary_event_ring, status_trb_addr);
        let waiter = async {
            let rem = data_future.await?.transfer_result_ok()?;
            status_future.await?.transfer_result_ok()?;
            if buf.len() < rem {
                Err("rem transfer size is larger than buf len")
            } else {
                Ok(buf.len() - rem)
            }
        };

        self.notify_ep(slot, dci)?;
        waiter.await
    }
    pub async fn request_set_config(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        config_value: u8,
    ) -> Result<usize> {
        info!("SET_CONFIGURATION: slot={slot}, config_value={config_value}");
        ctrl_ep_ring.push(
            SetupStageTrb::new(
                0,
                SetupStageTrb::REQ_SET_CONFIGURATION,
                config_value as u16,
                0,
                0,
            )
            .into(),
        )?;
        let trb_ptr_waiting =
            ctrl_ep_ring.push(StatusStageTrb::new_in().into())?;
        self.notify_ep(slot, 1)?;
        EventFuture::new_for_trb(&self.primary_event_ring, trb_ptr_waiting)
            .await?
            .transfer_result_ok()
    }
    pub async fn request_set_interface(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        interface_number: u8,
        alt_setting: u8,
    ) -> Result<usize> {
        info!(
            "SET_INTERFACE: slot={slot}, int,alt={},{}",
            interface_number, alt_setting
        );
        ctrl_ep_ring.push(
            SetupStageTrb::new(
                SetupStageTrb::REQ_TYPE_TO_INTERFACE,
                SetupStageTrb::REQ_SET_INTERFACE,
                alt_setting as u16,
                interface_number as u16,
                0,
            )
            .into(),
        )?;
        let trb_ptr_waiting =
            ctrl_ep_ring.push(StatusStageTrb::new_in().into())?;
        self.notify_ep(slot, 1)?;
        EventFuture::new_for_trb(&self.primary_event_ring, trb_ptr_waiting)
            .await?
            .transfer_result_ok()
    }
    pub async fn request_set_protocol(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        interface_number: u8,
        protocol: u8,
    ) -> Result<usize> {
        // protocol:
        // 0: Boot Protocol
        // 1: Report Protocol
        ctrl_ep_ring.push(
            SetupStageTrb::new(
                SetupStageTrb::REQ_TYPE_TO_INTERFACE
                    | SetupStageTrb::REQ_TYPE_TYPE_CLASS,
                SetupStageTrb::REQ_SET_PROTOCOL,
                protocol as u16,
                interface_number as u16,
                0,
            )
            .into(),
        )?;
        let trb_ptr_waiting =
            ctrl_ep_ring.push(StatusStageTrb::new_in().into())?;
        self.notify_ep(slot, 1)?;
        EventFuture::new_for_trb(&self.primary_event_ring, trb_ptr_waiting)
            .await?
            .transfer_result_ok()
    }

    //
    // Control In Transfers
    //

    /// returns actually transferred size
    async fn request_control_in_transfer(
        &self,
        slot: u8,
        ep_ring: &mut TransferRing,
        dci: usize,
        //
        setup_trb: SetupStageTrb,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        let data_trb = DataStageTrb::new_in(buf);
        let status_trb = StatusStageTrb::new_out();
        ep_ring.push(setup_trb.into())?;
        let data_trb_addr = ep_ring.push(data_trb.into())?;
        let status_trb_addr = ep_ring.push(status_trb.into())?;
        let data_future =
            EventFuture::new_for_trb(&self.primary_event_ring, data_trb_addr);
        let status_future =
            EventFuture::new_for_trb(&self.primary_event_ring, status_trb_addr);
        let waiter = async {
            let rem = data_future.await?.transfer_result_ok()?;
            status_future.await?.transfer_result_ok()?;
            if buf.len() < rem {
                Err("rem transfer size is larger than buf len")
            } else {
                Ok(buf.len() - rem)
            }
        };
        self.notify_ep(slot, dci)?;
        waiter.await
    }
    pub async fn request_get_configuration(
        &self,
        slot: u8,
        ep_ring: &mut TransferRing,
        dci: usize,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        // [usb_2_0] 9.4.2
        let setup_trb = SetupStageTrb::new(
            0b10000000, 8, /* GET_CONFIGURATION */
            0, 0, 1,
        );
        self.request_control_in_transfer(slot, ep_ring, dci, setup_trb, buf)
            .await
    }
    pub async fn request_get_interface(
        &self,
        slot: u8,
        ep_ring: &mut TransferRing,
        dci: usize,
        //
        interface_number: u8,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        // [usb_2_0] 9.4.4
        let setup_trb = SetupStageTrb::new(
            0b10000001,
            10, /* GET_INTERFACE */
            0,
            interface_number as u16,
            1,
        );
        self.request_control_in_transfer(slot, ep_ring, dci, setup_trb, buf)
            .await
    }
    pub async fn request_get_protocol(
        &self,
        slot: u8,
        ep_ring: &mut TransferRing,
        dci: usize,
        //
        interface_number: u8,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        // [hid_1_11] 7.2.5
        let setup_trb = SetupStageTrb::new(
            0b10100001,
            0x03, /* GET_PROTOCOL */
            0,
            interface_number as u16,
            1,
        );
        self.request_control_in_transfer(slot, ep_ring, dci, setup_trb, buf)
            .await
    }
    pub async fn request_get_status_of_device(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
    ) -> Result<(u8, u8)> {
        // [usb_2_0] 9.4.5
        // For device:
        // bit 0: is_self_powered
        // bit 1: enable_remote_wakeup
        let buf = vec![0u8; 2];
        let mut buf = Box::into_pin(buf.into_boxed_slice());
        let setup_trb =
            SetupStageTrb::new(0b10000000, 0x00 /* GET_STATUS */, 0, 0, 2);
        self.request_control_in_transfer(
            slot,
            ctrl_ep_ring,
            1,
            setup_trb,
            &mut buf,
        )
        .await?;
        Ok((buf[0], buf[1]))
    }
    pub async fn request_get_status_of_endpoint(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        endpoint_addr: u8,
    ) -> Result<(u8, u8)> {
        // [usb_2_0] 9.4.5
        // For endpoint:
        // bit 0: is_halted
        //
        // endpoint_addr.bit[7] = direction(0: Out/Control, 1: IN)
        // endpoint_addr.bit[0..4] = endpoint number
        let buf = vec![0u8; 2];
        let mut buf = Box::into_pin(buf.into_boxed_slice());
        let setup_trb = SetupStageTrb::new(
            0b10000010,
            0x00, /* GET_STATUS */
            0,
            endpoint_addr as u16,
            2,
        );
        self.request_control_in_transfer(
            slot,
            ctrl_ep_ring,
            1,
            setup_trb,
            &mut buf,
        )
        .await?;
        Ok((buf[0], buf[1]))
    }
    pub async fn request_descriptor(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        desc_type: usb::UsbDescriptorType,
        desc_index: u8,
        lang_id: u16,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        let setup_trb = SetupStageTrb::new(
            SetupStageTrb::REQ_TYPE_DIR_DEVICE_TO_HOST,
            SetupStageTrb::REQ_GET_DESCRIPTOR,
            (desc_type as u16) << 8 | (desc_index as u16),
            lang_id,
            buf.len() as u16,
        );
        self.request_control_in_transfer(slot, ctrl_ep_ring, 1, setup_trb, buf)
            .await
    }
    pub async fn request_descriptor_for_interface(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        desc_type: usb::UsbDescriptorType,
        desc_index: u8,
        w_index: u16,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        let setup_trb = SetupStageTrb::new(
            SetupStageTrb::REQ_TYPE_DIR_DEVICE_TO_HOST
                | SetupStageTrb::REQ_TYPE_TO_INTERFACE,
            SetupStageTrb::REQ_GET_DESCRIPTOR,
            (desc_type as u16) << 8 | (desc_index as u16),
            w_index,
            buf.len() as u16,
        );
        self.request_control_in_transfer(slot, ctrl_ep_ring, 1, setup_trb, buf)
            .await
    }
    pub async fn request_transfer_from_class_interface(
        &self,
        slot: u8,
        ctrl_ep_ring: &mut TransferRing,
        request: u8,
        value: u16,
        index: u16,
        buf: &mut Pin<Box<[u8]>>,
    ) -> Result<usize> {
        let setup_trb = SetupStageTrb::new(
            SetupStageTrb::REQ_TYPE_DIR_DEVICE_TO_HOST
                | SetupStageTrb::REQ_TYPE_TYPE_CLASS
                | SetupStageTrb::REQ_TYPE_TO_INTERFACE,
            request,
            value,
            index,
            buf.len() as u16,
        );
        self.request_control_in_transfer(slot, ctrl_ep_ring, 1, setup_trb, buf)
            .await
    }
    pub async fn request_report_bytes(
        &self,
        slot: u8,
        ep_ring: &mut TransferRing,
        dci: usize,
        buf: &mut Pin<Box<[u8]>>,
        interface_number: u8,
        report_type: u16,
    ) -> Result<usize> {
        // [HID] 7.2.1 Get_Report Request
        let setup_trb = SetupStageTrb::new(
            SetupStageTrb::REQ_TYPE_DIR_DEVICE_TO_HOST
                | SetupStageTrb::REQ_TYPE_TYPE_CLASS
                | SetupStageTrb::REQ_TYPE_TO_INTERFACE,
            SetupStageTrb::REQ_GET_REPORT,
            // report type:
            // 1: Input
            // 2: Output
            // 3: Feature
            report_type << 8, /* ReportType | ReportID=0 */
            interface_number as u16,
            buf.len() as u16,
        );
        self.request_control_in_transfer(slot, ep_ring, dci, setup_trb, buf)
            .await
    }
}

pub struct EventRing {
    ring: IoBox<TrbRing>,
    erst: IoBox<EventRingSegmentTableEntry>,
    cycle_state_ours: bool,
    erdp: Option<*mut u64>,
    wait_list: VecDeque<Weak<EventWaitInfo>>,
}
impl EventRing {
    fn new() -> Result<Self> {
        let ring = IoBox::new(TrbRing::default());
        let erst = IoBox::new(EventRingSegmentTableEntry::new(&ring)?);
        Ok(Self {
            ring,
            erst,
            cycle_state_ours: true,
            erdp: None,
            wait_list: Default::default(),
        })
    }
    pub fn ring_phys_addr(&self) -> u64 {
        self.ring.as_ref() as *const TrbRing as u64
    }
    fn set_erdp(&mut self, erdp: *mut u64) {
        self.erdp = Some(erdp);
    }
    fn erst_phys_addr(&self) -> u64 {
        self.erst.as_ref() as *const EventRingSegmentTableEntry as u64
    }
    /// Non-blocking
    fn pop(&mut self) -> Result<Option<GenericTrbEntry>> {
        if !self.has_next_event() {
            return Ok(None);
        }
        let e = self.ring.as_ref().current();
        let eptr = self.ring.as_ref().current_ptr() as u64;
        unsafe { self.ring.get_unchecked_mut() }
            .advance_index_notoggle(self.cycle_state_ours)?;
        unsafe {
            let erdp = self.erdp.expect("erdp is not set");
            write_volatile(erdp, eptr | (*erdp & 0b1111));
        }
        if self.ring.as_ref().current_index() == 0 {
            self.cycle_state_ours = !self.cycle_state_ours;
        }
        Ok(Some(e))
    }
    /// Hands over every event that is in the ring now to the tasks
    /// that wait for them.
    ///
    /// [xhci] 4.9.4 Event Ring Management: software processes the
    /// Event TRBs until it finds one whose Cycle bit does not match,
    /// which means that the ring is empty.
    async fn poll(&mut self) -> Result<()> {
        while let Some(e) = self.pop()? {
            let mut consumed = false;
            for w in &self.wait_list {
                if let Some(w) = w.upgrade() {
                    let w: &EventWaitInfo = w.as_ref();
                    if w.matches(&e) {
                        w.resolve(&e)?;
                        consumed = true;
                    }
                }
            }
            if !consumed {
                let slot = e.slot_id();
                info!(
                    "unhandled event: ttype={} {}, cc={} ({}), slot={slot}",
                    e.trb_type(),
                    e.trb_type_description(),
                    e.completion_code(),
                    e.completion_code_description(),
                );
                if e.completion_code()
                    == GenericTrbEntry::TRB_CC_ENDPOINT_NOT_ENABLED_ERROR
                {
                    if e.event_data() {
                        info!("  event data: {:#018X}", e.data());
                    } else {
                        info!("  for TRB at: {:#018X}", e.data());
                    }
                    info!("  at endpoint {}", e.endpoint_id());
                }
                if e.trb_type() == TrbType::TransferEvent as u32 {
                    info!("  for TRB at: {:#018X}", e.data());
                }
            }
            // cleanup stale waiters
            let stale_waiter_indices = self
                .wait_list
                .iter()
                .enumerate()
                .rev()
                .filter_map(|e| -> Option<usize> {
                    if e.1.strong_count() == 0 {
                        Some(e.0)
                    } else {
                        None
                    }
                })
                .collect::<Vec<usize>>();
            for k in stale_waiter_indices {
                self.wait_list.remove(k);
            }
        }
        Ok(())
    }
    fn has_next_event(&self) -> bool {
        self.ring.as_ref().current().cycle_state() == self.cycle_state_ours
    }
    pub fn register_waiter(&mut self, wait: &Rc<EventWaitInfo>) {
        let wait = Rc::downgrade(wait);
        self.wait_list.push_back(wait);
    }
}
#[repr(C, align(4096))]
struct EventRingSegmentTableEntry {
    ring_segment_base_address: u64,
    ring_segment_size: u16,
    _rsvdz: [u16; 3],
}
const _: () = assert!(size_of::<EventRingSegmentTableEntry>() == 4096);
impl EventRingSegmentTableEntry {
    fn new(ring: &IoBox<TrbRing>) -> Result<Self> {
        Ok(EventRingSegmentTableEntry {
            ring_segment_base_address: ring.as_ref() as *const TrbRing as u64,
            ring_segment_size: ring
                .as_ref()
                .num_trbs()
                .try_into()
                .or(Err("Too large num trbs"))?,
            _rsvdz: Default::default(),
        })
    }
}
#[repr(C, align(4096))]
#[derive(Default)]
struct TrbRing {
    trb: [Volatile<GenericTrbEntry>; Self::NUM_TRB],
    current_index: usize,
}
// Limiting the size of TrbRing to be equal or less than 4096
// to avoid crossing 64KiB boundaries. See Table 6-1 of xhci spec.
const _: () = assert!(size_of::<TrbRing>() <= 4096);
impl TrbRing {
    const NUM_TRB: usize = 16;
    const fn num_trbs(&self) -> usize {
        Self::NUM_TRB
    }
    fn write(&mut self, index: usize, trb: GenericTrbEntry) -> Result<()> {
        if index < self.trb.len() {
            self.trb[index].write(trb);
            Ok(())
        } else {
            Err("TrbRing Out of Range")
        }
    }
    fn phys_addr(&self) -> u64 {
        &self.trb[0] as *const Volatile<GenericTrbEntry> as u64
    }
    fn current_index(&self) -> usize {
        self.current_index
    }
    fn advance_index_notoggle(&mut self, cycle_ours: bool) -> Result<()> {
        if self.current().cycle_state() != cycle_ours {
            return Err("cycle state mismatch");
        }
        self.current_index = (self.current_index + 1) % self.trb.len();
        Ok(())
    }
    fn current(&self) -> GenericTrbEntry {
        self.trb(self.current_index)
    }
    fn trb(&self, index: usize) -> GenericTrbEntry {
        self.trb[index].read()
    }
    fn current_ptr(&self) -> usize {
        &self.trb[self.current_index] as *const Volatile<GenericTrbEntry>
            as usize
    }
    fn advance_index(&mut self, new_cycle: bool) -> Result<()> {
        if self.current().cycle_state() == new_cycle {
            return Err("cycle state does not change");
        }
        let mut current = self.current();
        current.set_cycle_state(new_cycle);
        self.write_current(current);
        self.current_index = (self.current_index + 1) % self.trb.len();
        Ok(())
    }
    fn write_current(&mut self, trb: GenericTrbEntry) {
        self.write(self.current_index, trb)
            .expect("writing to the current index shall not fail")
    }
}

#[derive(Debug, Copy, Clone)]
#[repr(u32)]
#[non_exhaustive]
#[derive(PartialEq, Eq)]
#[allow(unused)]
enum TrbType {
    Normal = 1,
    SetupStage = 2,
    DataStage = 3,
    StatusStage = 4,
    Link = 6,
    NoOpTransfer = 8,
    EnableSlotCommand = 9,
    DisableSlotCommand = 10,
    AddressDeviceCommand = 11,
    ConfigureEndpointCommand = 12,
    EvaluateContextCommand = 13,
    ResetEndpointCommand = 14,
    StopEndpointCommand = 15,
    SetTRDequeuePointerCommand = 16,
    ResetDeviceCommand = 17,
    NoOpCommand = 23,
    TransferEvent = 32,
    CommandCompletionEvent = 33,
    PortStatusChangeEvent = 34,
    HostControllerEvent = 37,
}

#[derive(Default, Clone, Debug)]
#[repr(C, align(16))]
pub struct GenericTrbEntry {
    data: Volatile<u64>,
    option: Volatile<u32>,
    control: Volatile<u32>,
}
const _: () = assert!(size_of::<GenericTrbEntry>() == 16);
impl GenericTrbEntry {
    const CTRL_BIT_INTERRUPT_ON_SHORT_PACKET: u32 = 1 << 2;
    const CTRL_BIT_INTERRUPT_ON_COMPLETION: u32 = 1 << 5;
    const CTRL_BIT_IMMEDIATE_DATA: u32 = 1 << 6;
    const CTRL_BIT_DATA_DIR_IN: u32 = 1 << 16;
    const CTRL_BIT_DATA_DIR_OUT: u32 = 0 << 16;
    fn trb_link(ring: &TrbRing) -> Self {
        let mut trb = GenericTrbEntry::default();
        trb.set_trb_type(TrbType::Link);
        trb.data.write(ring.phys_addr());
        trb.set_toggle_cycle(true);
        trb
    }
    pub fn set_cycle_state(&mut self, cycle: bool) {
        self.control.write_bits(0, 1, cycle.into()).unwrap()
    }
    fn set_toggle_cycle(&mut self, value: bool) {
        self.control.write_bits(1, 1, value.into()).unwrap()
    }
    fn data(&self) -> u64 {
        self.data.read()
    }
    pub fn trb_type_description(&self) -> &str {
        match self.trb_type() {
            32 => "TransferEvent",
            33 => "CommandCompletionEvent",
            34 => "PortStatusChangeEvent",
            _ => "?",
        }
    }
    fn cycle_state(&self) -> bool {
        self.control.read_bits(0, 1) != 0
    }
    pub fn cmd_enable_slot() -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::EnableSlotCommand);
        trb
    }
    pub fn cmd_disable_slot(slot: u8) -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::DisableSlotCommand);
        trb.set_slot_id(slot);
        trb
    }
    pub const TRB_CC_SUCCESS: u32 = 1;
    // "Babble" means the controller received more data from the device than
    // expected.
    pub const TRB_CC_BABBLE_DETECTED: u32 = 3;
    pub const TRB_CC_USB_TRANSACTION_ERROR: u32 = 4;
    pub const TRB_CC_TRB_ERROR: u32 = 5;
    pub const TRB_CC_STALL_ERROR: u32 = 6;
    pub const TRB_CC_BANDWIDTH_ERROR: u32 = 8;
    pub const TRB_CC_ENDPOINT_NOT_ENABLED_ERROR: u32 = 12;
    pub const TRB_CC_SHORT_PACKET: u32 = 13;
    pub const TRB_CC_PARAM_ERROR: u32 = 17;
    pub const TRB_CC_CONTEXT_STATE_ERROR: u32 = 19;
    pub const TRB_CC_STOPPED: u32 = 26;
    /// "The TD failed to complete because of an exceptional condition
    /// while a Stop Endpoint Command was in progress." Generated as a
    /// transfer event on the TRB that was in flight when Stop Endpoint
    /// fired — expected and benign during the bulk-OUT recovery dance.
    pub const TRB_CC_STOPPED_LENGTH_INVALID: u32 = 27;
    pub fn completion_code(&self) -> u32 {
        self.option.read_bits(24, 8)
    }
    pub fn transfer_length(&self) -> u32 {
        // For TransferEvent TRB
        self.option.read_bits(0, 24)
    }
    /// true if the `data` field contains a data from Event Data TRB.
    /// false if the `data` points to the TRB generated this event.
    pub fn event_data(&self) -> bool {
        self.control.read_bits(2, 1) != 0
    }
    pub fn completion_code_description(&self) -> &str {
        match self.completion_code() {
            Self::TRB_CC_SUCCESS => "Success",
            Self::TRB_CC_BABBLE_DETECTED => "Babble Detected Error",
            Self::TRB_CC_USB_TRANSACTION_ERROR => "USB Transaction Error",
            Self::TRB_CC_TRB_ERROR => "TRB Error",
            Self::TRB_CC_ENDPOINT_NOT_ENABLED_ERROR => "Endpoint Not Enabled",
            Self::TRB_CC_STALL_ERROR => "Stall Error",
            Self::TRB_CC_BANDWIDTH_ERROR => "Bandwidth Error",
            Self::TRB_CC_PARAM_ERROR => "Parameter Error",
            Self::TRB_CC_CONTEXT_STATE_ERROR => "Context State Error",
            Self::TRB_CC_STOPPED => "Stopped",
            Self::TRB_CC_STOPPED_LENGTH_INVALID => "Stopped - Length Invalid",
            _ => "?",
        }
    }
    pub fn cmd_result_ok(&self) -> Result<()> {
        if self.trb_type() != TrbType::CommandCompletionEvent as u32 {
            Err("Not a CommandCompletionEvent")
        } else if self.completion_code() == Self::TRB_CC_SUCCESS {
            Ok(())
        } else {
            info!(
                "Completion code was not Success. actual = {} ({})",
                self.completion_code(),
                self.completion_code_description()
            );
            Err("CompletionCode was not Success")
        }
    }
    /// Returns if the transfer itself succeeded regardless of the actual
    /// bytes transferred. ( = allowing TRB_CC_SHORT_PACKET)
    fn is_completion_code_transfer_ok(&self) -> bool {
        matches!(
            self.completion_code(),
            Self::TRB_CC_SUCCESS | Self::TRB_CC_SHORT_PACKET
        )
    }
    /// returns remaining transfer length (diff against requested transfer
    /// length)
    pub fn transfer_result_ok(&self) -> Result<usize> {
        if self.trb_type() != TrbType::TransferEvent as u32 {
            Err("Not a TransferEvent")
        } else if self.is_completion_code_transfer_ok() {
            Ok(self.transfer_length() as usize)
        } else {
            info!(
                "Failed TRB @ {:#018X}. CompletionCode = {} ({})",
                self.data(),
                self.completion_code(),
                self.completion_code_description()
            );
            Err("CompletionCode was not Success")
        }
    }

    fn slot_id(&self) -> u8 {
        self.control.read_bits(24, 8).try_into().unwrap()
    }
    fn set_slot_id(&mut self, slot: u8) {
        self.control.write_bits(24, 8, slot as u32).unwrap()
    }

    pub fn endpoint_id(&self) -> u32 {
        self.control.read_bits(16, 5)
    }
    fn set_endpoint_id(&mut self, dci: usize) {
        self.control.write_bits(16, 5, dci as u32).unwrap()
    }

    fn trb_type(&self) -> u32 {
        self.control.read_bits(10, 6)
    }
    fn set_trb_type(&mut self, trb_type: TrbType) {
        self.control.write_bits(10, 6, trb_type as u32).unwrap()
    }

    fn cmd_address_device(
        input_context: &IoBox<InputContext>,
        slot: u8,
    ) -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::AddressDeviceCommand);
        trb.data
            .write(input_context.as_ref() as *const InputContext as u64);
        trb.set_slot_id(slot);
        trb
    }
    pub fn cmd_evaluate_context(
        input_context: &IoBox<InputContext>,
        slot: u8,
    ) -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::EvaluateContextCommand);
        trb.data
            .write(input_context.as_ref() as *const InputContext as u64);
        trb.set_slot_id(slot);
        trb
    }
    pub fn cmd_configure_endpoint(
        input_context: &IoBox<InputContext>,
        slot: u8,
    ) -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::ConfigureEndpointCommand);
        trb.data
            .write(input_context.as_ref() as *const InputContext as u64);
        trb.set_slot_id(slot);
        trb
    }
    pub fn cmd_reset_endpoint(slot: u8, dci: usize) -> Self {
        // [xhci_1_2] 4.6.8 : Reset Endpoint
        // - If the endpoint is not in the Halted state... The xHC shall reject
        //   the command and generate... Context State Error.
        // [xhci_1_2] 6.4.3.7 : Reset Endpoint Command TRB
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::ResetEndpointCommand);
        trb.set_slot_id(slot);
        trb.set_endpoint_id(dci);
        trb
    }
    pub fn cmd_stop_endpoint(slot: u8, dci: usize) -> Self {
        let mut trb = Self::default();
        trb.data.write(0);
        trb.option.write(0);
        trb.set_trb_type(TrbType::StopEndpointCommand);
        trb.set_slot_id(slot);
        trb.set_endpoint_id(dci);
        trb
    }
    /// [xhci_1_2] 4.6.10 / 6.4.3.9 — used after Stop Endpoint to point the
    /// controller's per-endpoint dequeue pointer at the start of a
    /// freshly reset transfer ring. `new_deq_ptr` must be 16-byte
    /// aligned; `cycle_state` is the producer cycle state we want the
    /// controller to expect at that position.
    pub fn cmd_set_tr_dequeue_pointer(
        slot: u8,
        dci: usize,
        new_deq_ptr: u64,
        cycle_state: bool,
    ) -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::SetTRDequeuePointerCommand);
        // Dword 0/1: New TR Dequeue Pointer (>>4-aligned), bit 0 = DCS.
        let dcs_bit = if cycle_state { 1u64 } else { 0u64 };
        trb.data.write((new_deq_ptr & !0xFu64) | dcs_bit);
        trb.set_slot_id(slot);
        trb.set_endpoint_id(dci);
        trb
    }
    pub fn cmd_reset_device(slot: u8) -> Self {
        let mut trb = Self::default();
        trb.set_trb_type(TrbType::ResetDeviceCommand);
        trb.set_slot_id(slot);
        trb
    }
}
#[cfg(test)]
mod command_trb_tests {
    use super::*;

    #[test_case]
    fn commands_with_input_context_point_to_it() {
        let input_context = IoBox::new(InputContext::default());
        let addr = input_context.as_ref() as *const InputContext as u64;
        let configure =
            GenericTrbEntry::cmd_configure_endpoint(&input_context, 2);
        let evaluate = GenericTrbEntry::cmd_evaluate_context(&input_context, 2);
        assert_eq!(
            configure.trb_type(),
            TrbType::ConfigureEndpointCommand as u32
        );
        assert_eq!(evaluate.trb_type(), TrbType::EvaluateContextCommand as u32);
        for trb in [configure, evaluate] {
            assert_eq!(trb.data(), addr);
            assert_eq!(trb.slot_id(), 2);
        }
    }
    #[test_case]
    fn commands_for_endpoint_carry_slot_and_dci() {
        // [xhci_1_2] 6.4.3.7, 6.4.3.8: Endpoint ID is in the bits 20:16
        // and Slot ID in the bits 31:24 of the last word
        let reset = GenericTrbEntry::cmd_reset_endpoint(2, 3);
        let stop = GenericTrbEntry::cmd_stop_endpoint(2, 3);
        assert_eq!(reset.trb_type(), TrbType::ResetEndpointCommand as u32);
        assert_eq!(stop.trb_type(), TrbType::StopEndpointCommand as u32);
        for trb in [reset, stop] {
            assert_eq!(trb.control.read() >> 16, (2 << 8) | 3);
            assert_eq!((trb.slot_id(), trb.endpoint_id()), (2, 3));
        }
    }
    #[test_case]
    fn disable_slot_command_carries_the_slot() {
        // [xhci_1_2] 6.4.3.3 Disable Slot Command TRB
        let trb = GenericTrbEntry::cmd_disable_slot(3);
        assert_eq!(trb.trb_type(), TrbType::DisableSlotCommand as u32);
        assert_eq!(trb.trb_type(), 10);
        assert_eq!(trb.slot_id(), 3);
        assert_eq!(trb.data(), 0);
    }
}
#[cfg(test)]
mod event_trb_tests {
    use super::*;

    fn event(trb_type: TrbType, completion_code: u32) -> GenericTrbEntry {
        let mut trb = GenericTrbEntry::default();
        trb.set_trb_type(trb_type);
        trb.option.write_bits(24, 8, completion_code).unwrap();
        trb
    }

    #[test_case]
    fn command_result_follows_completion_code() {
        let succeeded = event(
            TrbType::CommandCompletionEvent,
            GenericTrbEntry::TRB_CC_SUCCESS,
        );
        assert!(succeeded.cmd_result_ok().is_ok());
        assert_eq!(succeeded.completion_code_description(), "Success");
        assert_eq!(succeeded.trb_type_description(), "CommandCompletionEvent");
        let failed = event(
            TrbType::CommandCompletionEvent,
            GenericTrbEntry::TRB_CC_CONTEXT_STATE_ERROR,
        );
        assert!(failed.cmd_result_ok().is_err());
        assert_eq!(failed.completion_code_description(), "Context State Error");
        // Short Packet and Babble Detected Error are the results of a
        // transfer, so a command has not succeeded with them
        for code in [
            GenericTrbEntry::TRB_CC_SHORT_PACKET,
            GenericTrbEntry::TRB_CC_BABBLE_DETECTED,
        ] {
            let trb = event(TrbType::CommandCompletionEvent, code);
            assert!(trb.cmd_result_ok().is_err());
        }
        // The event of a transfer is not the result of a command
        let transfer =
            event(TrbType::TransferEvent, GenericTrbEntry::TRB_CC_SUCCESS);
        assert!(transfer.cmd_result_ok().is_err());
    }
    #[test_case]
    fn transfer_result_follows_completion_code() {
        // A short packet is how a device ends a transfer early
        for code in [
            GenericTrbEntry::TRB_CC_SUCCESS,
            GenericTrbEntry::TRB_CC_SHORT_PACKET,
        ] {
            let trb = event(TrbType::TransferEvent, code);
            assert_eq!(trb.transfer_result_ok(), Ok(0));
        }
        // [xhci_1_2] 4.10.2.4: the xHC halts the endpoint on a Babble
        // Detected Error, and the data over the size of the TD is lost
        for code in [
            GenericTrbEntry::TRB_CC_BABBLE_DETECTED,
            GenericTrbEntry::TRB_CC_STALL_ERROR,
        ] {
            let trb = event(TrbType::TransferEvent, code);
            assert!(trb.transfer_result_ok().is_err());
        }
    }
}
// Following From<*Trb> impls are safe
// since GenericTrbEntry generated from any TRB will be valid.
impl From<SetupStageTrb> for GenericTrbEntry {
    fn from(trb: SetupStageTrb) -> GenericTrbEntry {
        unsafe { transmute(trb) }
    }
}
impl From<DataStageTrb> for GenericTrbEntry {
    fn from(trb: DataStageTrb) -> GenericTrbEntry {
        unsafe { transmute(trb) }
    }
}
impl From<StatusStageTrb> for GenericTrbEntry {
    fn from(trb: StatusStageTrb) -> GenericTrbEntry {
        unsafe { transmute(trb) }
    }
}
impl From<NormalTrb> for GenericTrbEntry {
    fn from(trb: NormalTrb) -> GenericTrbEntry {
        unsafe { transmute(trb) }
    }
}
impl From<NoOpTransferTrb> for GenericTrbEntry {
    fn from(trb: NoOpTransferTrb) -> GenericTrbEntry {
        unsafe { transmute(trb) }
    }
}

pub struct TransferRing {
    ring: IoBox<TrbRing>,
    cycle_state_ours: bool,
}
impl TransferRing {
    pub fn ring_phys_addr(&self) -> u64 {
        self.ring.as_ref() as *const TrbRing as u64
    }
    /// The Dequeue Cycle State (DCS) the controller should use to
    /// recognize the *next* TRB this ring will produce as valid.
    /// Beware: this is **not** equal to the producer's own cycle
    /// state — `push()` writes the source TRB with the producer
    /// cycle then immediately flips that slot's cycle bit via
    /// `advance_index(!self.cycle_state_ours)`, so a freshly pushed
    /// (controller-valid) slot always carries `!cycle_state_ours`.
    /// Set TR Dequeue Pointer must use that inverted value.
    pub fn dequeue_cycle_state(&self) -> bool {
        !self.cycle_state_ours
    }
    /// Wipe the ring back to its post-`Default::default()` shape:
    /// every slot zeroed, current_index back to 0, cycle bit reset,
    /// Link TRB at the last slot reinstated. Intended to be paired
    /// with the xHCI Stop Endpoint + Set TR Dequeue Pointer dance —
    /// after the controller acknowledges Set TR Dequeue Pointer
    /// pointing at this fresh ring, push() will operate cleanly
    /// again.
    pub fn reset(&mut self) {
        let link_trb = GenericTrbEntry::trb_link(self.ring.as_ref());
        let ring = unsafe { self.ring.get_unchecked_mut() };
        for i in 0..TrbRing::NUM_TRB - 1 {
            let _ = ring.write(i, GenericTrbEntry::default());
        }
        let _ = ring.write(TrbRing::NUM_TRB - 1, link_trb);
        ring.current_index = 0;
        self.cycle_state_ours = false;
    }
    pub fn push(&mut self, mut src: GenericTrbEntry) -> Result<u64> {
        // Calling get_unchecked_mut() here is safe
        // as far as this function does not move the ring out.
        let ring = unsafe { self.ring.get_unchecked_mut() };
        if ring.current().cycle_state() != self.cycle_state_ours {
            return Err("Command Ring is Full");
        }
        src.set_cycle_state(self.cycle_state_ours);
        let dst_ptr = ring.current_ptr();
        ring.write_current(src);
        ring.advance_index(!self.cycle_state_ours)?;
        if ring.current().trb_type() == TrbType::Link as u32 {
            // Reached to Link TRB. Let's skip it and toggle the cycle.
            ring.advance_index(!self.cycle_state_ours)?;
            self.cycle_state_ours = !self.cycle_state_ours;
        }
        // The returned ptr will be used for waiting on command completion
        // events.
        Ok(dst_ptr as u64)
    }
}
impl Default for TransferRing {
    fn default() -> Self {
        let mut this = Self {
            ring: IoBox::new(TrbRing::default()),
            cycle_state_ours: false,
        };
        let link_trb = GenericTrbEntry::trb_link(this.ring.as_ref());
        unsafe { this.ring.get_unchecked_mut() }
            .write(TrbRing::NUM_TRB - 1, link_trb)
            .expect("failed to write a link trb");
        this
    }
}

#[derive(Debug, Default)]
struct EventWaitCond {
    trb_type: Option<TrbType>,
    trb_addr: Option<u64>,
    slot: Option<u8>,
}

#[derive(Debug)]
pub struct EventWaitInfo {
    cond: EventWaitCond,
    trbs: Mutex<VecDeque<GenericTrbEntry>>,
}
impl EventWaitInfo {
    fn matches(&self, trb: &GenericTrbEntry) -> bool {
        if let Some(trb_type) = self.cond.trb_type {
            if trb.trb_type() != trb_type as u32 {
                return false;
            }
        }
        if let Some(slot) = self.cond.slot {
            if trb.slot_id() != slot {
                return false;
            }
        }
        if let Some(trb_addr) = self.cond.trb_addr {
            if trb.data() != trb_addr {
                return false;
            }
        }
        true
    }
    fn resolve(&self, trb: &GenericTrbEntry) -> Result<()> {
        self.trbs.under_locked(&|trbs| -> Result<()> {
            trbs.push_back(trb.clone());
            Ok(())
        })
    }
}

// Interface to access PORTSC registers
//
// [xhci] 5.4.8: PORTSC
// OperationalBase + (0x400 + 0x10 * (n - 1))
// where n = Port Number (1, 2, ..., MaxPorts)
pub struct PortSc {
    entries: Vec<Rc<PortScEntry>>,
}
impl PortSc {
    fn new(bar: &BarMem64, cap_regs: &CapabilityRegisters) -> Self {
        let base = unsafe { bar.addr().add(cap_regs.caplength()).add(0x400) }
            as *mut u32;
        let num_ports = cap_regs.num_of_ports();
        let mut entries = Vec::new();
        for port in 1..=num_ports {
            // SAFETY: This is safe since the result of ptr calculation
            // always points to a valid PORTSC entry under the condition.
            let ptr = unsafe { base.add((port - 1) * 4) };
            entries.push(Rc::new(PortScEntry::new(ptr)));
        }
        assert!(entries.len() == num_ports);
        Self { entries }
    }
    fn port_range(&self) -> Range<usize> {
        1..self.entries.len() + 1
    }
    pub fn get(&self, port: usize) -> Option<Rc<PortScEntry>> {
        self.entries.get(port.wrapping_sub(1)).cloned()
    }
}
// 4.19.1.1 USB2 Root Hub Port
// Figure 4-25: USB2 Root Hub Port State Machine
// Powered-off -- Wr(PP=1) -> Disconnected
// Disconnected -- CCS=1 -> Disabled
// Disabled -- Wr(PR=1) -> Reset
// Reset -- PR=0 -> Enabled
#[derive(Debug)]
#[allow(dead_code)]
pub enum PortState {
    // Values: (PP, CCS, PED, PR)
    PoweredOff,   // (0, 0, 0, 0)
    Disconnected, // (1, 0, 0, 0)
    Disabled,     // (1, 1, 0, 0)
    Enabled,      // (1, 1, 1, 0)
    Reset,        // (1, 1, 0, 1)
    TestMode,     // (1, _, _, 1)
    Unknown {
        pp: bool,
        ccs: bool,
        ped: bool,
        pr: bool,
    },
}
impl From<&PortScEntry> for PortState {
    fn from(portsc: &PortScEntry) -> Self {
        let pp = portsc.pp();
        let ccs = portsc.ccs();
        let ped = portsc.ped();
        let pr = portsc.pr();
        match (pp as u8, ccs as u8, ped as u8, pr as u8) {
            (0, 0, 0, 0) => Self::PoweredOff,
            (1, 0, 0, 0) => Self::Disconnected,
            (1, 1, 0, 0) => Self::Disabled,
            (1, 1, 1, 0) => Self::Enabled,
            (1, 1, 0, 1) => Self::Reset,
            (1, _, _, 1) => Self::TestMode,
            (_, _, _, _) => Self::Unknown { pp, ccs, ped, pr },
        }
    }
}

#[repr(C)]
pub struct PortScEntry {
    ptr: Mutex<*mut u32>,
}
impl PortScEntry {
    fn new(ptr: *mut u32) -> Self {
        Self {
            ptr: Mutex::new(ptr),
        }
    }
    pub fn value(&self) -> u32 {
        let portsc = self.ptr.lock();
        unsafe { read_volatile(*portsc) }
    }
    fn bit(&self, pos: usize) -> bool {
        (self.value() & (1 << pos)) != 0
    }
    fn ccs(&self) -> bool {
        // CCS - Current Connect Status - ROS
        self.bit(0)
    }
    fn csc(&self) -> bool {
        // CSC - Connect Status Change - RW1CS
        self.bit(17)
    }
    fn clear_csc(&self) {
        self.assert_bit(17);
    }
    fn assert_bit(&self, pos: usize) {
        const PRESERVE_MASK: u32 = 0b01001111000000011111111111101001;
        let portsc = self.ptr.lock();
        let old = unsafe { read_volatile(*portsc) };
        unsafe { write_volatile(*portsc, (old & PRESERVE_MASK) | (1 << pos)) }
    }
    fn pp(&self) -> bool {
        // PP - Port Power - RWS
        self.bit(9)
    }
    fn assert_pp(&self) {
        // PP - Port Power - RWS
        self.assert_bit(9)
    }
    pub fn pr(&self) -> bool {
        // PR - Port Reset - RW1S
        self.bit(4)
    }
    pub fn assert_pr(&self) {
        // PR - Port Reset - RW1S
        self.assert_bit(4)
    }
    pub fn pls(&self) -> u32 {
        // PLS - Port Link State - RWS
        extract_bits(self.value(), 5, 4)
    }
    pub async fn reset_port(&self) {
        self.assert_pp();
        while !self.pp() {
            yield_execution().await
        }
        if self.ccs() {
            self.assert_pr();
            // Skip waiting for PR to be 0 as it may not be 0 when a device is
            // not connected.
            while self.pr() {
                yield_execution().await
            }
        }
    }
    pub fn ped(&self) -> bool {
        // PED - Port Enabled/Disabled - RW1CS
        self.bit(1)
    }
    pub fn is_enabled(&self) -> bool {
        self.pp() && self.ccs() && self.ped() && !self.pr()
    }
    pub fn max_packet_size(&self) -> Result<u16> {
        match self.port_speed() {
            UsbMode::FullSpeed | UsbMode::LowSpeed => Ok(8),
            UsbMode::HighSpeed => Ok(64),
            UsbMode::SuperSpeed => Ok(512),
            _ => Err("Unknown Protocol Speeed ID"),
        }
    }
    pub fn port_state(&self) -> PortState {
        PortState::from(self)
    }
    pub fn port_speed(&self) -> UsbMode {
        // Port Speed - ROS
        // Returns Protocol Speed ID (PSI). See 7.2.1 of xhci spec.
        // Default mapping is in Table 7-13: Default USB Speed ID Mapping.
        match extract_bits(self.value(), 10, 4) {
            1 => UsbMode::FullSpeed,
            2 => UsbMode::LowSpeed,
            3 => UsbMode::HighSpeed,
            4 => UsbMode::SuperSpeed,
            v => UsbMode::Unknown(v),
        }
    }
}
impl Debug for PortScEntry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "PortSc {{ value:{:#010X}, speed:{:?}, state:{:?}, PLS: {:?} }}",
            self.value(),
            self.port_speed(),
            self.port_state(),
            self.pls(),
        )
    }
}
#[cfg(test)]
mod port_state_tests {
    use super::*;

    // What a port tells while its PORTSC register has the value `portsc`
    fn state_and_pls(mut portsc: u32) -> (PortState, u32) {
        let port = PortScEntry::new(&mut portsc as *mut u32);
        (port.port_state(), port.pls())
    }

    #[test_case]
    fn port_state_follows_portsc() {
        // [xhci_1_2] 5.4.8 PORTSC: CCS is bit 0, PED is bit 1, PR is bit 4,
        // PLS is bits 8:5 and PP is bit 9. The first two values are what
        // the xHC of QEMU shows for a port without and with a device.
        let disconnected = state_and_pls(0x0002_02a0);
        assert!(matches!(disconnected, (PortState::Disconnected, 5)));
        let connected = state_and_pls(0x0002_0ee1);
        assert!(matches!(connected, (PortState::Disabled, 7)));
        let in_reset = state_and_pls(0x0000_0e11);
        assert!(matches!(in_reset, (PortState::Reset, 0)));
        let enabled = state_and_pls(0x0000_0e03);
        assert!(matches!(enabled, (PortState::Enabled, 0)));
        let powered_off = state_and_pls(0);
        assert!(matches!(powered_off, (PortState::PoweredOff, 0)));
    }
}

// [xhci] 4.7 Doorbells
// index 0: for the host controller
// index 1-255: for device contexts (index by a Slot ID)
// DO NOT implement Copy trait - this should be the only instance to have the
// ptr.
pub struct Doorbell {
    ptr: Mutex<*mut u32>,
}
impl Doorbell {
    /// # Safety
    /// `db_base` should be a valid doorbell base address and `for_slot` should
    /// be less than or equal num_slots
    pub unsafe fn new(db_base: *mut u8, for_slot: usize) -> Self {
        let ptr = db_base.add(4 * for_slot) as *mut u32;
        Self {
            ptr: Mutex::new(ptr),
        }
    }
    // [xhci] 5.6 Doorbell Registers
    // bit 0..8: DB Target
    // bit 8..16: RsvdZ
    // bit 16..32: DB Task ID
    // index 0: for the host controller
    // index 1-255: for device contexts (index by a Slot ID)
    pub fn notify(&self, target: u8, task: u16) {
        let value = (target as u32) | ((task as u32) << 16);
        // SAFETY: This is safe as long as the ptr is valid
        unsafe {
            write_volatile(*self.ptr.lock(), value);
        }
    }
}
#[cfg(test)]
mod doorbell_tests {
    use super::*;

    #[test_case]
    fn doorbell_of_each_slot_is_4_bytes_apart() {
        // In place of the doorbell registers of an xHC
        let mut regs = [0u32; 4];
        let regs = regs.as_mut_ptr();
        // SAFETY: regs has the doorbells for the slots up to 3
        let doorbell = unsafe { Doorbell::new(regs as *mut u8, 2) };
        // [xhci_1_2] 5.6: DB Target in bits 7:0, DB Stream ID in bits 31:16
        doorbell.notify(3, 0x1234);
        let written: [u32; 4] =
            core::array::from_fn(|i| unsafe { read_volatile(regs.add(i)) });
        assert_eq!(written, [0, 0, 0x1234_0003, 0]);
    }
}
#[derive(Clone)]
pub struct EventFuture {
    wait_on: Rc<EventWaitInfo>,
    _pinned: PhantomPinned,
}
impl EventFuture {
    fn new(event_ring: &Mutex<EventRing>, cond: EventWaitCond) -> Self {
        let wait_on = EventWaitInfo {
            cond,
            trbs: Default::default(),
        };
        let wait_on = Rc::new(wait_on);
        event_ring.lock().register_waiter(&wait_on);
        Self {
            wait_on,
            _pinned: PhantomPinned,
        }
    }
    pub fn new_for_trb(event_ring: &Mutex<EventRing>, trb_addr: u64) -> Self {
        let trb_addr = Some(trb_addr);
        Self::new(
            event_ring,
            EventWaitCond {
                trb_addr,
                ..Default::default()
            },
        )
    }
}
impl Future for EventFuture {
    type Output = Result<GenericTrbEntry>;
    fn poll(
        self: Pin<&mut Self>,
        _: &mut Context,
    ) -> Poll<Result<GenericTrbEntry>> {
        let mut_self = unsafe { self.get_unchecked_mut() };
        if let Some(trb) = mut_self.wait_on.trbs.lock().pop_front() {
            Poll::Ready(Ok(trb))
        } else {
            Poll::Pending
        }
    }
}

#[repr(C, align(32))]
#[derive(Default)]
pub struct InputControlContext {
    drop_context_bitmap: u32,
    add_context_bitmap: u32,
    data: [u32; 6],
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<InputControlContext>() == 0x20);
impl InputControlContext {
    pub fn add_context(&mut self, dci: usize) -> Result<()> {
        if dci < 32 {
            self.add_context_bitmap |= 1 << dci;
            self.drop_context_bitmap &= !(1 << dci);
            Ok(())
        } else {
            Err("Input context index out of range")
        }
    }
    pub fn drop_context(&mut self, dci: usize) -> Result<()> {
        if dci < 32 {
            self.drop_context_bitmap |= 1 << dci;
            self.add_context_bitmap &= !(1 << dci);
            Ok(())
        } else {
            Err("Input context index out of range")
        }
    }
    pub fn drop_all_optional_endpoints(&mut self) {
        self.drop_context_bitmap |= !0b11;
    }
}
#[cfg(test)]
mod input_control_context_tests {
    use super::*;

    #[test_case]
    fn add_and_drop_flags_take_each_other_back() {
        let mut ctx = InputControlContext::default();
        // The slot context (DCI 0) and the endpoint 1 IN (DCI 3)
        ctx.add_context(0).unwrap();
        ctx.add_context(3).unwrap();
        assert_eq!(ctx.add_context_bitmap, 0b1001);
        assert_eq!(ctx.drop_context_bitmap, 0);
        ctx.drop_context(3).unwrap();
        assert_eq!(ctx.add_context_bitmap, 0b0001);
        assert_eq!(ctx.drop_context_bitmap, 0b1000);
        ctx.add_context(3).unwrap();
        assert_eq!(ctx.add_context_bitmap, 0b1001);
        assert_eq!(ctx.drop_context_bitmap, 0);
        assert!(ctx.drop_context(32).is_err());
    }
    #[test_case]
    fn slot_and_control_endpoint_are_not_dropped() {
        // [xhci_1_2] 4.6.6: a Configure Endpoint Command does not use the
        // Drop Context flags D0 and D1
        let mut ctx = InputControlContext::default();
        ctx.drop_all_optional_endpoints();
        assert_eq!(ctx.drop_context_bitmap, !0b11);
        assert_eq!(ctx.add_context_bitmap, 0);
    }
}

#[repr(C, align(4096))]
#[derive(Default)]
pub struct InputContext {
    input_ctrl_ctx: InputControlContext,
    device_ctx: DeviceContext,
    //
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<InputContext>() <= 4096);
impl InputContext {
    pub fn set_ep_ctx(&mut self, dci: usize, ep_ctx: EndpointContext) {
        self.device_ctx.ep_ctx[dci - 1] = ep_ctx
    }
    pub fn set_slot_context(&mut self, slot_ctx: SlotContext) {
        self.device_ctx.slot_ctx = slot_ctx
    }
    pub fn set_input_ctrl_ctx(&mut self, input_ctrl_ctx: InputControlContext) {
        self.input_ctrl_ctx = input_ctrl_ctx
    }
    pub fn set_port_speed(&mut self, psi: UsbMode) -> Result<()> {
        self.device_ctx.slot_ctx.set_port_speed(psi)
    }
    pub fn set_root_hub_port_number(&mut self, port: usize) -> Result<()> {
        self.device_ctx.slot_ctx.set_root_hub_port_number(port)
    }
    pub fn set_last_valid_dci(&mut self, dci: usize) -> Result<()> {
        self.device_ctx.slot_ctx.set_last_valid_dci(dci)
    }
    pub fn device_ctx(&self) -> &DeviceContext {
        &self.device_ctx
    }
}
impl Debug for InputContext {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "InputContext {{ add: {:#034b}, drop: {:#034b} }}",
            self.input_ctrl_ctx.add_context_bitmap,
            self.input_ctrl_ctx.drop_context_bitmap
        )
    }
}

#[derive(Debug, Copy, Clone)]
#[repr(u8)]
#[derive(PartialEq, Eq)]
pub enum EndpointType {
    IsochOut = 1,
    BulkOut = 2,
    InterruptOut = 3,
    Control = 4,
    IsochIn = 5,
    BulkIn = 6,
    InterruptIn = 7,
}
impl TryFrom<u32> for EndpointType {
    type Error = &'static str;
    fn try_from(value: u32) -> Result<Self> {
        match value {
            1 => Ok(Self::IsochOut),
            2 => Ok(Self::BulkOut),
            3 => Ok(Self::InterruptOut),
            4 => Ok(Self::Control),
            5 => Ok(Self::IsochIn),
            6 => Ok(Self::BulkIn),
            7 => Ok(Self::InterruptIn),
            _ => Err("Failed to convert EndpointType"),
        }
    }
}
#[cfg(test)]
mod endpoint_type_tests {
    use super::*;

    #[test_case]
    fn endpoint_type_from_its_value() {
        // [xhci_1_2] Table 6-9: Endpoint Type (EP Type)
        assert_eq!(EndpointType::try_from(4), Ok(EndpointType::Control));
        assert_eq!(EndpointType::try_from(6), Ok(EndpointType::BulkIn));
        assert_eq!(EndpointType::try_from(7), Ok(EndpointType::InterruptIn));
        // 0 is for an endpoint context that is not valid
        assert!(EndpointType::try_from(0).is_err());
        assert!(EndpointType::try_from(8).is_err());
    }
}

#[derive(PartialEq, Eq, Debug, Copy, Clone)]
pub enum UsbMode {
    Unknown(u32),
    FullSpeed,
    LowSpeed,
    HighSpeed,
    SuperSpeed,
}
impl UsbMode {
    pub fn psi(&self) -> u32 {
        match *self {
            Self::FullSpeed => 1,
            Self::LowSpeed => 2,
            Self::HighSpeed => 3,
            Self::SuperSpeed => 4,
            Self::Unknown(psi) => psi,
        }
    }
}

#[derive(Copy, Clone)]
#[repr(C, align(16))]
pub struct SetupStageTrb {
    // [xHCI] 6.4.1.2.1 Setup Stage TRB
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    option: u32,
    control: u32,
}
const _: () = assert!(size_of::<SetupStageTrb>() == 16);
impl SetupStageTrb {
    // bmRequest bit[7]: Data Transfer Direction
    //      0: Host to Device
    //      1: Device to Host
    pub const REQ_TYPE_DIR_DEVICE_TO_HOST: u8 = 1 << 7;
    pub const REQ_TYPE_DIR_HOST_TO_DEVICE: u8 = 0 << 7;
    // bmRequest bit[5..=6]: Request Type
    //      0: Standard
    //      1: Class
    //      2: Vendor
    //      _: Reserved
    //pub const REQ_TYPE_TYPE_STANDARD: u8 = 0 << 5;
    pub const REQ_TYPE_TYPE_CLASS: u8 = 1 << 5;
    pub const REQ_TYPE_TYPE_VENDOR: u8 = 2 << 5;
    // bmRequest bit[0..=4]: Recipient
    //      0: Device
    //      1: Interface
    //      2: Endpoint
    //      3: Other
    //      _: Reserved
    pub const REQ_TYPE_TO_DEVICE: u8 = 0;
    pub const REQ_TYPE_TO_INTERFACE: u8 = 1;
    //pub const REQ_TYPE_TO_ENDPOINT: u8 = 2;
    //pub const REQ_TYPE_TO_OTHER: u8 = 3;

    pub const REQ_GET_REPORT: u8 = 1;
    pub const REQ_SET_REPORT: u8 = 9;

    pub const REQ_GET_DESCRIPTOR: u8 = 6;
    pub const REQ_SET_CONFIGURATION: u8 = 9;
    pub const REQ_SET_INTERFACE: u8 = 11;
    pub const REQ_SET_PROTOCOL: u8 = 0x0b;

    pub fn new(
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> Self {
        // Table 4-7: USB SETUP Data to Data Stage TRB and Status Stage TRB
        // mapping
        const TRT_NO_DATA_STAGE: u32 = 0;
        const TRT_OUT_DATA_STAGE: u32 = 2;
        const TRT_IN_DATA_STAGE: u32 = 3;
        let transfer_type = if length == 0 {
            TRT_NO_DATA_STAGE
        } else if request & Self::REQ_TYPE_DIR_DEVICE_TO_HOST != 0 {
            TRT_IN_DATA_STAGE
        } else {
            TRT_OUT_DATA_STAGE
        };
        Self {
            request_type,
            request,
            value,
            index,
            length,
            option: 8,
            control: transfer_type << 16
                | (TrbType::SetupStage as u32) << 10
                | GenericTrbEntry::CTRL_BIT_IMMEDIATE_DATA,
        }
    }
}

#[derive(Copy, Clone)]
#[repr(C, align(16))]
pub struct NoOpTransferTrb {
    buf: u64,
    option: u32,
    control: u32,
}
const _: () = assert!(size_of::<NoOpTransferTrb>() == 16);
impl Default for NoOpTransferTrb {
    fn default() -> Self {
        Self {
            buf: 0,
            option: 0,
            control: (TrbType::NoOpTransfer as u32) << 10
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION,
        }
    }
}

#[derive(Copy, Clone)]
#[repr(C, align(16))]
pub struct DataStageTrb {
    buf: u64,
    option: u32,
    control: u32,
}
const _: () = assert!(size_of::<DataStageTrb>() == 16);
impl DataStageTrb {
    pub fn new_in(buf: &mut Pin<Box<[u8]>>) -> Self {
        Self {
            buf: buf.as_ptr() as u64,
            option: buf.len() as u32,
            control: (TrbType::DataStage as u32) << 10
                | GenericTrbEntry::CTRL_BIT_DATA_DIR_IN
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_SHORT_PACKET,
        }
    }
    pub fn new_out(buf: &mut Pin<Box<[u8]>>) -> Self {
        Self {
            buf: buf.as_ptr() as u64,
            option: buf.len() as u32,
            control: (TrbType::DataStage as u32) << 10
                | GenericTrbEntry::CTRL_BIT_DATA_DIR_OUT
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_SHORT_PACKET,
        }
    }
}

#[derive(Copy, Clone)]
#[repr(C, align(16))]
pub struct NormalTrb {
    buf: u64,
    option: u32,
    control: u32,
}
const _: () = assert!(size_of::<NormalTrb>() == 16);
impl NormalTrb {
    pub fn new_in(buf: &mut Pin<Box<[u8]>>) -> Self {
        Self {
            buf: buf.as_ptr() as u64,
            option: buf.len() as u32,
            control: (TrbType::Normal as u32) << 10
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_SHORT_PACKET,
        }
    }
    pub fn new_out(buf: &Pin<Box<[u8]>>) -> Self {
        Self {
            buf: buf.as_ptr() as u64,
            option: buf.len() as u32,
            control: (TrbType::Normal as u32) << 10
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION,
        }
    }
}
#[cfg(test)]
mod transfer_trb_tests {
    use super::*;

    #[test_case]
    fn normal_trb_carries_buffer_and_length() {
        let mut buf = Box::into_pin(vec![0u8; 8].into_boxed_slice());
        let trb: GenericTrbEntry = NormalTrb::new_in(&mut buf).into();
        // [xhci_1_2] 6.4.1.1 Normal TRB
        assert_eq!(trb.trb_type(), TrbType::Normal as u32);
        assert_eq!(trb.data(), buf.as_ptr() as u64);
        assert_eq!(trb.option.read(), 8);
        // The xHC reports the transfer when it ends, short or not
        let ioc_and_isp = GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION
            | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_SHORT_PACKET;
        assert_eq!(trb.control.read() & ioc_and_isp, ioc_and_isp);
    }
    #[test_case]
    fn data_stage_trb_tells_direction() {
        let mut buf = Box::into_pin(vec![0u8; 8].into_boxed_slice());
        let trb_in: GenericTrbEntry = DataStageTrb::new_in(&mut buf).into();
        let trb_out: GenericTrbEntry = DataStageTrb::new_out(&mut buf).into();
        // [xhci_1_2] 6.4.1.2.2 Data Stage TRB: Direction (DIR)
        let dir = GenericTrbEntry::CTRL_BIT_DATA_DIR_IN;
        assert_eq!(trb_in.control.read() & dir, dir);
        assert_eq!(trb_out.control.read() & dir, 0);
        for trb in [trb_in, trb_out] {
            assert_eq!(trb.trb_type(), TrbType::DataStage as u32);
            assert_eq!(trb.data(), buf.as_ptr() as u64);
            assert_eq!(trb.option.read(), 8);
        }
    }
    #[test_case]
    fn no_op_trb_asks_for_an_event() {
        let trb: GenericTrbEntry = NoOpTransferTrb::default().into();
        // [xhci_1_2] 6.4.1.4 No Op TRB
        assert_eq!(trb.trb_type(), TrbType::NoOpTransfer as u32);
        assert_eq!(trb.data(), 0);
        assert_eq!(trb.option.read(), 0);
        let ioc = GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION;
        assert_eq!(trb.control.read() & ioc, ioc);
    }
    #[test_case]
    fn normal_trb_for_out_carries_buffer_and_length() {
        let buf = Box::into_pin(vec![0u8; 8].into_boxed_slice());
        let trb: GenericTrbEntry = NormalTrb::new_out(&buf).into();
        assert_eq!(trb.trb_type(), TrbType::Normal as u32);
        assert_eq!(trb.data(), buf.as_ptr() as u64);
        assert_eq!(trb.option.read(), 8);
        // The host sends all of the buffer, so there is no short packet
        // to be told about
        let ioc = GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION;
        let isp = GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_SHORT_PACKET;
        assert_eq!(trb.control.read() & (ioc | isp), ioc);
    }
}

// Status stage direction will be opposite of the data.
// If there is no data transfer, status direction should be "in".
// See Table 4-7 of xHCI spec.
#[derive(Copy, Clone)]
#[repr(C, align(16))]
pub struct StatusStageTrb {
    reserved: u64,
    option: u32,
    control: u32,
}
const _: () = assert!(size_of::<StatusStageTrb>() == 16);
impl StatusStageTrb {
    fn new_out() -> Self {
        Self {
            reserved: 0,
            option: 0,
            control: (TrbType::StatusStage as u32) << 10
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION,
        }
    }
    pub fn new_in() -> Self {
        Self {
            reserved: 0,
            option: 0,
            control: (TrbType::StatusStage as u32) << 10
                | GenericTrbEntry::CTRL_BIT_DATA_DIR_IN
                | GenericTrbEntry::CTRL_BIT_INTERRUPT_ON_COMPLETION,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::block_on;

    fn transfer_event_for(trb_addr: u64) -> GenericTrbEntry {
        let mut e = GenericTrbEntry::default();
        e.set_trb_type(TrbType::TransferEvent);
        e.data.write(trb_addr);
        // The Cycle bit of an event that the xHC has written matches
        // the state that an EventRing starts with.
        e.set_cycle_state(true);
        e
    }
    #[test_case]
    fn one_poll_of_the_event_ring_hands_over_all_the_events_in_it() {
        const TRBS: [u64; 3] = [0x1000, 0x2000, 0x3000];
        let result = block_on(async {
            let mut ring = EventRing::new()?;
            // Stands for the ERDP register of the xHC.
            let mut erdp = 0u64;
            ring.set_erdp(&mut erdp);
            // The xHC has written three events before the task that
            // polls the ring gets its turn.
            for (i, trb_addr) in TRBS.iter().enumerate() {
                // SAFETY: The ring stays where it is.
                unsafe { ring.ring.get_unchecked_mut() }
                    .write(i, transfer_event_for(*trb_addr))?;
            }
            let last_event = ring.ring.as_ref().trb.as_ptr() as u64 + 2 * 16;
            let ring = Mutex::new(ring);
            let waiters = TRBS.map(|t| EventFuture::new_for_trb(&ring, t));
            ring.lock().poll().await?;
            // Every waiter has its event now, the last one too.
            for (waiter, trb_addr) in waiters.iter().zip(TRBS) {
                let event = waiter.wait_on.trbs.lock().pop_front();
                assert_eq!(event.map(|e| e.data()), Some(trb_addr));
            }
            // The xHC has been told that all three are done.
            assert_eq!(erdp, last_event);
            Ok(())
        });
        assert_eq!(result, Ok(()));
    }
    #[test_case]
    fn cmd_set_tr_dequeue_pointer_follows_the_layout_of_the_spec() {
        // [xhci_1_2] 6.4.3.9: bits 63:4 of the first 8 bytes hold the
        // New TR Dequeue Pointer, and bit 0 the Dequeue Cycle State.
        let trb = GenericTrbEntry::cmd_set_tr_dequeue_pointer(
            3,
            5,
            0x1234_5670,
            true,
        );
        assert_eq!(trb.data(), 0x1234_5671);
        assert_eq!(trb.slot_id(), 3);
        assert_eq!(trb.endpoint_id(), 5);
        assert_eq!(trb.trb_type(), TrbType::SetTRDequeuePointerCommand as u32);
        let trb = GenericTrbEntry::cmd_set_tr_dequeue_pointer(
            3,
            5,
            0x1234_5670,
            false,
        );
        assert_eq!(trb.data(), 0x1234_5670);
    }
    // Push more TRBs than the ring has slots, so that the ring goes
    // around once, and return where each TRB was put, as an offset from
    // the start of the ring.
    fn push_around_the_ring(ring: &mut TransferRing) -> Vec<u64> {
        (0..TrbRing::NUM_TRB + 4)
            .map(|_| {
                let trb_addr = ring.push(GenericTrbEntry::default()).unwrap();
                trb_addr - ring.ring_phys_addr()
            })
            .collect()
    }
    #[test_case]
    fn transfer_ring_reset_makes_the_ring_as_good_as_new() {
        let mut ring = TransferRing::default();
        let offsets_of_a_new_ring = push_around_the_ring(&mut ring);
        ring.reset();
        assert_eq!(push_around_the_ring(&mut ring), offsets_of_a_new_ring);
    }
    #[test_case]
    fn dequeue_cycle_state_is_the_cycle_bit_of_the_next_trb() {
        let mut ring = TransferRing::default();
        // Twice around the ring, to see both values of the Cycle bit.
        for _ in 0..TrbRing::NUM_TRB * 2 {
            let dcs = ring.dequeue_cycle_state();
            let trb_addr = ring.push(GenericTrbEntry::default()).unwrap();
            let index = (trb_addr - ring.ring_phys_addr()) as usize / 16;
            assert_eq!(ring.ring.as_ref().trb(index).cycle_state(), dcs);
        }
    }
}
