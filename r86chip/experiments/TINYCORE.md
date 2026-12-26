# TinyCore direct boot

Use the [cost comparison](JIT_COST.md) for exact intervals. Run from
the repository root with the local TinyCore ISO and the Rust
`riscv32im-unknown-none-elf` target.

```sh
export CARGO_TARGET_DIR=tmp/target-intern
python3 -B r86chip/experiments/tinycore.py --engine rtl --reference --jit \
  --prefix --x86-steps 1000000 --out tmp/r86chip/tiny-jit
```

[Machine preparation](../firmware/machine.rs) decompresses the kernel
and initrd from `refs/TinyCore-current.iso` on the host, adds a serial
marker script, and prepares 128 MiB of guest RAM. The firmware starts at
native PC 0x1000 in a 512 MiB model. It executes the shared machine in
[the ISS](../sim/rv32.rs). With `--engine rtl` the wrapper also executes
the same image through the caches in Verilator.

The optional host reference independently runs the preloaded guest.
[compare_machine.py](compare_machine.py) compares registers, flags, EIP,
TSC, serial and the guest RAM digest. `--boundaries` adds step, CR0,
CR3 and register observations after each slice. See [the ABI](../firmware/machine_abi.rs).
`--prefix` accepts an exact step endpoint with status 4 and EBREAK.
Without it, the firmware must print the requested marker and stop with
status 3. A prefix establishes no complete boot or Lua result.

Select `--extensions` for standalone interpreter arithmetic and memory.
Use `--arithmetic-only` to keep memory in software. This also works with
`--jit` to reproduce the [Windows](B1_JIT.md) division of work between
the interpreter and translator. JIT execution must have a positive native step and
invocation count. `--lua` adds the [Lua workload](workloads/verify.lua),
requires its marker for completion and checks JIT user execution on a full
run. The independent [interpreter goal](../design/INTERPRETER.md) counts
only runs with translation disabled.
