//! Load the optional Windows components only on the first WHP request.
//! The SDK types describe the native ABI. The loader retains both DLLs for
//! the lifetime of the process, including the cancellation thread.
use super::*;
use std::sync::OnceLock;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::w;

// SDK layout checks, including the largest x64 exit union arm.
const _: () = {
    assert!(size_of::<WHV_RUN_VP_EXIT_CONTEXT>() == 224);
    assert!(size_of::<WHV_REGISTER_VALUE>() == 16);
    assert!(size_of::<WHV_EMULATOR_CALLBACKS>() == 48);
};

pub(super) type PartitionHandle = WHV_PARTITION_HANDLE;
pub(super) type Cancel = unsafe extern "system" fn(PartitionHandle, u32, u32) -> HRESULT;

macro_rules! imports {
    ($($dll:literal { $($field:ident : $name:ident ($($ty:ty),*)),+ $(,)? })+) => {
        pub(super) struct Api {
            $($(pub $field: unsafe extern "system" fn($($ty),*)->HRESULT,)+)+
        }
        impl Api {
            fn load()->Result<Self,String> {
                // SAFETY: only system DLLs. Every signature below follows
                // WinHvPlatform.h or WinHvEmulation.h, including pointer widths.
                unsafe {
                    $(
                        let module=LoadLibraryExW(w!($dll),None,LOAD_LIBRARY_SEARCH_SYSTEM32)
                            .map_err(|e|format!("Cannot load {} ({e})",$dll))?;
                        $(
                            let address=GetProcAddress(module,windows::core::PCSTR(concat!(stringify!($name),"\0").as_ptr()))
                                .ok_or_else(||format!("{} is unavailable",stringify!($name)))?;
                            let $field=std::mem::transmute::<_,unsafe extern "system" fn($($ty),*)->HRESULT>(address);
                        )+
                    )+
                    Ok(Self{$($($field,)+)+})
                }
            }
        }
    };
}

imports! {
    "WinHvPlatform.dll" {
        capability: WHvGetCapability(WHV_CAPABILITY_CODE,*mut c_void,u32,*mut u32),
        create: WHvCreatePartition(*mut PartitionHandle),
        property: WHvSetPartitionProperty(PartitionHandle,WHV_PARTITION_PROPERTY_CODE,*const c_void,u32),
        setup: WHvSetupPartition(PartitionHandle),
        delete: WHvDeletePartition(PartitionHandle),
        create_vp: WHvCreateVirtualProcessor(PartitionHandle,u32,u32),
        delete_vp: WHvDeleteVirtualProcessor(PartitionHandle,u32),
        map: WHvMapGpaRange(PartitionHandle,*const c_void,u64,u64,WHV_MAP_GPA_RANGE_FLAGS),
        unmap: WHvUnmapGpaRange(PartitionHandle,u64,u64),
        get: WHvGetVirtualProcessorRegisters(PartitionHandle,u32,*const WHV_REGISTER_NAME,u32,*mut WHV_REGISTER_VALUE),
        set: WHvSetVirtualProcessorRegisters(PartitionHandle,u32,*const WHV_REGISTER_NAME,u32,*const WHV_REGISTER_VALUE),
        translate: WHvTranslateGva(PartitionHandle,u32,u64,WHV_TRANSLATE_GVA_FLAGS,*mut WHV_TRANSLATE_GVA_RESULT,*mut u64),
        run: WHvRunVirtualProcessor(PartitionHandle,u32,*mut c_void,u32),
        cancel: WHvCancelRunVirtualProcessor(PartitionHandle,u32,u32)
    }
    "WinHvEmulation.dll" {
        create_emu: WHvEmulatorCreateEmulator(*const WHV_EMULATOR_CALLBACKS,*mut *mut c_void),
        destroy_emu: WHvEmulatorDestroyEmulator(*mut c_void),
        io: WHvEmulatorTryIoEmulation(*mut c_void,*mut c_void,*const WHV_VP_EXIT_CONTEXT,*const WHV_X64_IO_PORT_ACCESS_CONTEXT,*mut WHV_EMULATOR_STATUS),
        mmio: WHvEmulatorTryMmioEmulation(*mut c_void,*mut c_void,*const WHV_VP_EXIT_CONTEXT,*const WHV_MEMORY_ACCESS_CONTEXT,*mut WHV_EMULATOR_STATUS)
    }
}

pub(super) fn check(status: HRESULT, operation: &str) -> Result<(), String> {
    if status.is_err() {
        return Err(format!("WHP {operation} failed (0x{:08X})", status.0));
    }
    Ok(())
}

impl Api {
    pub fn available() -> Result<&'static Self, String> {
        static SYSTEM: OnceLock<Result<Api, String>> = OnceLock::new();
        SYSTEM.get_or_init(|| {
            let api=Self::load()?;
            let mut present=0i32;
            // SAFETY: WHvCapabilityCodeHypervisorPresent returns a BOOL.
            check(unsafe{(api.capability)(WHvCapabilityCodeHypervisorPresent,(&raw mut present).cast(),4,std::ptr::null_mut())},"hypervisor detection")?;
            if present==0{return Err("The Windows hypervisor is not running.".into());}
            Ok(api)
        }).as_ref().map_err(|cause|format!("{cause}\nEnable Windows Hypervisor Platform in Windows Features and restart Windows, or select Interpreter."))
    }
}

pub(super) struct Partition {
    pub api: &'static Api,
    pub handle: PartitionHandle,
    pub emulator: *mut c_void,
    vp: bool,
}
impl Drop for Partition {
    fn drop(&mut self) {
        // SAFETY: the timer has joined and the virtual processor is stopped.
        unsafe {
            if !self.emulator.is_null() {
                let _ = (self.api.destroy_emu)(self.emulator);
            }
            if self.vp {
                let _ = (self.api.delete_vp)(self.handle, 0);
            }
            let _ = (self.api.delete)(self.handle);
        }
    }
}

#[repr(C, align(16))]
pub(super) struct Values<const N: usize>(pub [WHV_REGISTER_VALUE; N]);

impl Partition {
    pub fn new() -> Result<Self, String> {
        let api = Api::available()?;
        let mut handle = PartitionHandle::default();
        // SAFETY: each call receives a live handle and a typed in/out buffer.
        unsafe {
            check((api.create)(&mut handle), "create partition")?;
            let mut p = Self {
                api,
                handle,
                emulator: std::ptr::null_mut(),
                vp: false,
            };
            let count = 1u32;
            check(
                (api.property)(
                    handle,
                    WHvPartitionPropertyCodeProcessorCount,
                    (&raw const count).cast(),
                    4,
                ),
                "set processor count",
            )?;
            // CPUID and unsupported MSRs use r86's CPU model. Use the r86
            // realtime TSC when the host provides the RDTSC exit.
            let mut supported = 0u64;
            check(
                (api.capability)(
                    WHvCapabilityCodeExtendedVmExits,
                    (&raw mut supported).cast(),
                    8,
                    std::ptr::null_mut(),
                ),
                "read extended exits",
            )?;
            let exits = 3u64 | (supported & 8);
            check(
                (api.property)(
                    handle,
                    WHvPartitionPropertyCodeExtendedVmExits,
                    (&raw const exits).cast(),
                    8,
                ),
                "set extended exits",
            )?;
            // Route the basic, hypervisor and extended leaves probed by PC
            // software through r86 even when WHP supplies native defaults.
            let leaves: Vec<u32> = (0..=0x20)
                .chain(0x40000000..=0x40000010)
                .chain(0x80000000..=0x80000020)
                .collect();
            check(
                (api.property)(
                    handle,
                    WHvPartitionPropertyCodeCpuidExitList,
                    leaves.as_ptr().cast(),
                    std::mem::size_of_val(leaves.as_slice()) as u32,
                ),
                "set CPUID exits",
            )?;
            check((api.setup)(handle), "setup partition")?;
            check((api.create_vp)(handle, 0, 0), "create processor")?;
            p.vp = true;
            check(
                (api.create_emu)(&io::CALLBACKS, &mut p.emulator),
                "create I/O emulator",
            )?;
            Ok(p)
        }
    }

    pub fn registers<const N: usize>(
        &self,
        names: [WHV_REGISTER_NAME; N],
    ) -> Result<Values<N>, String> {
        let mut values = Values([WHV_REGISTER_VALUE::default(); N]);
        // SAFETY: both arrays have N entries, values is aligned for the SDK.
        check(
            unsafe {
                (self.api.get)(
                    self.handle,
                    0,
                    names.as_ptr(),
                    N as u32,
                    values.0.as_mut_ptr(),
                )
            },
            "get registers",
        )?;
        Ok(values)
    }
    pub fn set<const N: usize>(
        &self,
        names: [WHV_REGISTER_NAME; N],
        values: [WHV_REGISTER_VALUE; N],
    ) -> Result<(), String> {
        let values = Values(values);
        // SAFETY: same lengths and alignment as registers().
        check(
            unsafe { (self.api.set)(self.handle, 0, names.as_ptr(), N as u32, values.0.as_ptr()) },
            "set registers",
        )
    }
    pub fn words<const N: usize>(&self, names: [WHV_REGISTER_NAME; N]) -> Result<[u64; N], String> {
        // SAFETY: callers supply only 64-bit register names.
        Ok(self.registers(names)?.0.map(|r| unsafe { r.Reg64 }))
    }
    pub fn write<const N: usize>(
        &self,
        names: [WHV_REGISTER_NAME; N],
        words: [u64; N],
    ) -> Result<(), String> {
        self.set(
            names,
            words.map(|word| {
                let mut r = WHV_REGISTER_VALUE::default();
                r.Reg64 = word;
                r
            }),
        )
    }
}
