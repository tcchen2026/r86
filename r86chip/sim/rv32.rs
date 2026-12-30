//! Executable ISA gold standard for r86chip: use `Core::new` for the current
//! model; `Core::step` defines instruction decoding and architectural effects.
//! Change this ISS and its behavior tests before changing the Chisel core.
//! Functional only: multiply/divide here do not specify hardware latency.
//!
//! # Reading the executable specification
//!
//! The current ISA is RV32IM + Zifencei + Zba/Zbb/Zbs + private x86 arithmetic/status (0x0b),
//! guest translation/context (0x2b), guest memory (0x5b), and address-calculation
//! and bank-control (0x7b) instructions, plus the translator words described
//! under "Translator words" below. All instructions occupy one little-endian
//! 32-bit word. Low bits select RV/custom (11), bank-1 GLD (01),
//! bank-1 GLINK (10) or bank-1 GCMP (00, except the illegal zero word).
//! `step` fetches one word, reads its
//! operands, checks effects and completes it or returns a precise native trap.
//!
//! `Core` documents the architectural state. `address` and the beginning/end of
//! `step` establish fault ordering. The opcode arms describe ordinary RV words
//! and each custom operation next to the code that implements them. The M helper
//! spells out multiplication/division corner cases. `load_elf` is host setup,
//! outside instruction execution. Behavioral examples are in `rv32_tests.rs`;
//! `b1_tests.rs` compares emitted RV code with the shared x86 interpreter.
//!
//! # Instructions added by r86chip
//!
//! RV32IM and FENCE.I retain their ordinary meanings. RV32 Zba uses the standard
//! OP encoding (0x33), funct7=0x10, funct3=2/4/6 for SH1ADD/SH2ADD/SH3ADD:
//! rd = (OLD rs1 << 1/2/3) + OLD rs2, modulo 2^32. Both inputs are read before
//! rd changes; x0 still discards writes. No flags, memory, bank or guest context
//! changes occur. Other funct3 values with funct7=0x10 are illegal, and RV64's
//! .uw forms are absent. These are register address calculations, not accesses:
//! an x86 segment/TLB check still belongs to a subsequent guest memory word.
//!
//! RV32 Zbb and Zbs use the same register and status rules. Their OP and
//! OP-IMM arms in `step` list legal funct7/funct3 and imm12 combinations.
//! The unary operations read OLD rs1. Register counts and bit indices use
//! OLD rs2[4:0], immediate forms use bits 24:20. No other state changes.
//!
//! Native LH, LHU, LW, SH and SW accept any byte address in ordinary RAM.
//! The effective address wraps to u32, the byte span does not. A transfer
//! may span two words, cache lines or 4 KiB pages. Validate the whole span
//! before writing either word. An absent byte faults at the original address
//! even when rd=x0. The single hart sees the completed access before the
//! next instruction. There is no inter-hart atomicity guarantee. Unaligned
//! accesses touching the device half of the address space trap before any
//! device transfer. This does not change instruction or guest-memory checks.
//!
//! XBLW and XBSW use the native LW and SW opcodes with funct3=6 in bank 0
//! of a two-bank core. The base is an active rs1. XBLW writes parked rd
//! and XBSW reads parked rs2. These use ordinary native displacements,
//! alignment, device and fault rules, including accesses for parked x0.
//! No bank switch, flag or guest-translation change occurs. Reject the
//! encoding before an access in bank 1 or on a single-bank core.
//!
//! The context operations
//! below use custom-3 (opcode 0x7b); arithmetic/status operations follow them.
//! `rd`/`rs1` refer to the normal RV encoding fields; "bank1_reg" names a
//! register index in the parked bank, not an address or an x86 register number.
//!
//! | Instruction | Encoding after opcode | Allowed bank and effect |
//! |---|---|---|
//! | XENTER rs1 | funct3=4, rd=0, imm12=0 | Bank 0: save PC+4, select bank 1, jump to bank-0 rs1's value |
//! | XLEAVE reason | funct3=5, rd=rs1=0, imm12=reason | Bank 1: record unsigned reason and PC+4, restore bank 0 and its continuation |
//! | XREAD rd, bank1_reg | funct3=6, funct7=0, rs2=0, rs1=bank1_reg | Bank 0: copy a parked register into active rd |
//! | XINFO rd, selector | funct3=6, funct7=1, rs2=0, rs1=selector | Bank 0: read leave reason (0), saved bank-1 PC (1), or ISA identity (2) |
//! | XWRITE bank1_reg, rs1 | funct3=7, imm12=0, rd=bank1_reg | Bank 0: copy active rs1's value into a parked register |
//!
//! The one-bank interpreter configuration omits XENTER, XLEAVE, XREAD,
//! XINFO, XWRITE, XPUSHRET and the entire 0x6b jump and budget group.
//! These words trap as illegal before any address check, service or write.
//! Bank-1-only words remain illegal. XJcc, XEA and same-bank services work
//! normally. The two-bank configuration is the default.
//!
//! Both banks have a read-zero/write-discard x0. Invalid operand fields, bank
//! usage and XINFO selectors trap. XENTER checks four-byte target alignment
//! before changing banks; nested entry is illegal. A native trap does not itself
//! perform XLEAVE. The opcode arms below define exact ordering and fault values.
//!
//! XJcc cc, offset also uses custom-3: funct3=3, rs1=cc (0..15), rs2=0,
//! and the ordinary signed 13-bit B-immediate fields (bit 0 implicit zero).
//! The rd field is part of that displacement, NOT a destination register.
//! Test COMMITTED x86 status, then branch relative to this native PC when true;
//! otherwise continue at PC+4. Both flag values and all GPRs remain unchanged.
//! This word is available in either bank, including a one-bank core. It does
//! not dispatch a guest address, advance guest EIP/time, validate a translation
//! or switch banks. The emitter/runtime owns those checks around native links.
//! Reserved cc/rs2 encodings are illegal even when the condition would be false.
//! A taken halfword-aligned target traps before changing PC; an untaken target
//! is not checked. An aligned inaccessible target completes the branch and
//! faults on the next fetch. Address addition wraps like an ordinary RV branch.
//!
//! # Arithmetic and EFLAGS: custom-0 (opcode 0x0b)
//!
//! All operations below have the same meaning in either RF bank. There is
//! ONE shared guest status pair, not one pair per native register context.
//! Ordinary RV instructions preserve both values. Status uses the x86 positions
//! CF=0, PF=2, AF=4, ZF=6, SF=7, OF=11 (mask 0x8d5); other bits are always zero.
//! Both committed and pending status reset to zero. No lazy flag recipe exists.
//!
//! | Instruction | Encoding after opcode | Effect |
//! |---|---|---|
//! | XALU[.C] rd, rs1, rs2, lane, op | funct3=lane (0..3); funct7 described below | Compute/merge a result into rd; replace pending status; .C also publishes it |
//! | XMERGE rd, rs1, rs2, lane, high_source | funct3=lane (0..3); funct7=0x40 or 0x50 | Copy rs2's selected lane into the OLD rs1 container, then write rd; preserve both status values |
//! | XFLOAD rs1 | funct3=4, rd=0, imm12=0 | Set both status values to rs1 & 0x8d5; discard any old pending flags |
//! | XFGET rd, rs1 | funct3=5, imm12=0 | rd = (rs1 & !0x8d5) OR committed status; no flag changes |
//! | XFCOMMIT rd, rs1 | funct3=6, imm12=0 | Copy rs1 to rd AND publish pending status atomically as one native instruction |
//! | XCOND rd, cc | funct3=7, imm12=0, rs1=cc (0..15) | Set rd to 0/1 from committed status and the x86 condition code |
//! | XCOND.R rd, rs1, rs2 | funct3=7, funct7=1 | Set rd to 0/1 from EFLAGS in rs1 and condition rs2[3:0]. Ignores high opcode bits and leaves both status sets intact |
//!
//! XALU lane: 0=32 bits, 1=low word, 2=low byte, 3=high byte (bits 15:8).
//! funct7 bits 2:0 select ADD/OR/ADC/SBB/AND/SUB/XOR/NEG respectively.
//! Bit 3 selects .C: commit the new status with the result in this native word.
//! Bit 4 selects rs2's high byte; it is legal only for byte lanes. Bit 5
//! preserves incoming CF and is legal only for ADD/SUB (INC/DEC use rhs=1).
//! Bit 6 is reserved zero. NEG requires rs2=0 and bits 4/5 zero;
//! it negates rs1's selected lane. Invalid forms trap before changing any state.
//!
//! XMERGE reuses the lane numbering and rs2 high-byte selector above, with
//! funct7 bit 6 set. Bits 3:0 and 5 must be zero; bit 4 selects source bits 15:8
//! and is legal only for byte lanes. Without it the source is the low 8/16/32
//! bits of rs2. Replace only rs1's destination lane: in particular AH <- BL and
//! AL <- AH read both OLD containers even when all operands alias. Lane 0 copies
//! all of rs2. No third RF read is needed: preserved bits come from rs1, never
//! implicitly from rd. rd=x0 discards the data but still checks the encoding.
//! Neither committed nor pending flags change, including between a staged
//! XALU and XFCOMMIT. XMERGE performs no sign extension or memory operation.
//!
//! Operands are read before any write, including rd aliases. XALU merges its
//! narrow result into the ORIGINAL rs1 value, so no third RF read is needed.
//! rd=x0 discards the result but still computes pending status: CMP uses SUB
//! and TEST uses AND this way. ADC/SBB read COMMITTED CF, not a previous pending
//! result. Each XALU replaces pending flags from the same committed input; an
//! ordinary RV calculation or XFGET does not publish them. XFCOMMIT leaves the
//! pending value equal to the newly committed value; it has no validity token.
//! .C lets a fault-free register operation publish result/status together without
//! an extra commit word. It must not precede a still-fallible guest operation.
//!
//! ADD/ADC/SUB/SBB/NEG define all six status bits. CF means carry for addition
//! and BORROW for subtraction. PF is even parity of the low result byte, AF the
//! carry/borrow across bit 3; ZF/SF/OF use the selected width before lane merging.
//! Both operands are narrowed before computing flags, including sign-extended
//! immediates. Logic sets PF/ZF/SF and clears CF/OF; undefined AF is cleared to
//! match the shared interpreter's policy, not an x86 guarantee. Preserved CF
//! comes from committed status. MOV/LEA/NOT use RV/Zba/XMERGE operations and
//! touch no flags.
//! These register operations never access memory. GLD below explicitly
//! uses a guest view.
//!
//! A fault after XALU leaves committed status unchanged. The translator must
//! keep its result in a TEMPORARY until the guest instruction cannot fail;
//! XFCOMMIT can then copy that result into a live guest GPR with the flags. It
//! does not commit a store, EIP, time or multiple guest GPRs. These still require
//! the software boundary protocol. Native traps stop in place; they do not undo
//! earlier native register writes. XLEAVE discards pending flags by replacing
//! them with committed status, but performs no GPR rollback or flag export.
//! XENTER preserves both status values. Native banking is not a transaction.
//!
//! The translator holds non-arithmetic EFLAGS in bank-1 x18. XFLOAD on
//! entry and XFGET at export transfer arithmetic status. Firmware cannot
//! overwrite shared status while an invocation is suspended.
//!
//! # Software-filled guest TLB: custom-1 (opcode 0x2b)
//!
//! Directly decoded words manage separate DATA and FETCH tables, shared by both
//! RF banks. Both cache 4 KiB mappings and reset invalid. Data has 1024 direct-mapped
//! entries (linear index 21:12, tag 31:22) with two banks and 512 (index 20:12,
//! tag 31:21) with one bank. Fetch has four (index 13:12, tag 31:14).
//! Fetch intent selects the fetch table; all other intents select data. There is
//! no search of the other table on a miss. Software qualifies a mapping
//! for the CURRENT guest access context before filling it. Data tags include
//! the exact published CPL (zero before first context installation). Entries
//! contain no CR3, segment, PTE, guest-physical identity or page-walker state.
//!
//! | Instruction | Encoding after opcode | Effect |
//! |---|---|---|
//! | XTLOOK rd, rs1, mode | funct3=0, imm12=mode | Probe guest linear address rs1; rd=native byte address on hit, 0xffffffff on service |
//! | XTFILL.D rs1, rs2 | funct3=1, rd=0, funct7=0 | Replace only rs1's DATA slot with its guest tag and rs2's native page/RW proof |
//! | XTFILL.I rs1, rs2 | funct3=1, rd=0, funct7=1 | Replace only rs1's FETCH slot with its guest tag and rs2's native page/X proof |
//! | XTINVAL rs1 | funct3=2, rd=0, imm12=0 | Invalidate rs1's indexed slot in BOTH tables, including their colliding pages |
//! | XTFLUSH | funct3=3, rd=rs1=0, imm12=0 | Invalidate every entry; no native instruction-cache effect |
//! | XTREGION rs1, rs2 | funct3=4, rd=0, funct7=0 | Set native guest-RAM window [rs1,rs2), then invalidate every entry |
//!
//! XTLOOK mode bits 1:0 select size: 0=byte, 1=word, 2=dword; 3 is illegal.
//! Bits 3:2 select intent: 0=read, 1=write, 2=instruction fetch, 3=read-modify-write.
//! All upper mode bits must be zero. Both XTFILL forms take a guest address in rs1.
//! rs2 bits 31:12 hold the native RAM page base. Normal data fills use bits
//! 0/1 for read/write. Fetch fills use bit 2 for execute. Other low bits
//! must be zero, with one exception for a data fill described below.
//! Invalid metadata or funct7 > 1 traps
//! without changing EITHER table. Zero
//! rights are legal and can never hit. Rights are software proofs, not raw x86
//! PTE bits: e.g. RMW requires BOTH read and write, fetch requires the fetch bit.
//! Publication replaces rights; it never merges them with an older proof.
//!
//! XTFILL.D with low twelve bits 9 grants page reads and writes confined
//! to the single 64-byte range containing rs1. Both ends of a write or RMW
//! must fit that range. The additional write proof belongs to the latest
//! data fill only. Any legal data fill, XTINVAL, changed context or flush revokes it.
//! A fetch fill leaves it intact. Software must revoke the proof before
//! publishing code that depends on any byte of the range, including aliases.
//!
//! To establish data and execute proofs for the same page, issue both forms.
//! They have independent lifetimes: a data fill cannot grant/revoke execute,
//! nor can an execute fill grant/revoke data access. Software invalidation must
//! retire all affected proofs before their source assumptions stop being valid.
//!
//! A probe returns the service sentinel on an invalid/tag-mismatching entry,
//! insufficient rights, or an address not naturally aligned for its width.
//! Thus no probe certifies a page-split/wrapping access. No successful pointer
//! can equal the service sentinel because of the window rule below.
//! There is no restriction to positive/signed native addresses and
//! native page zero is valid if the configured window includes it.
//!
//! XTREGION's BASE and LIMIT are native byte addresses, both 4 KiB aligned,
//! BASE <= LIMIT. Invalid values cause IllegalInstruction and preserve the old
//! window/table. Equal bounds disable fills. Reset bounds are both zero, so no
//! fill can become usable until firmware configures a window. LIMIT is exclusive
//! and must fit u32; consequently the last native 4 KiB page is not cacheable.
//! This avoids an overflowing endpoint or an ambiguous successful -1 result.
//! A well-encoded XTFILL whose page lies outside [BASE,LIMIT) completes by
//! INVALIDATING its selected table's slot; the other table is untouched. It
//! cannot publish a pointer into firmware/metadata.
//! In-range pages are wholly contained because all bounds are page-aligned.
//! Region changes and XTFLUSH always flush BOTH tables, even for identical
//! bounds. XTINVAL clears both indexed slots regardless of the stored CPL.
//! A new data fill likewise replaces the indexed slot across all CPLs.
//!
//! Firmware and r86's interpreter/JIT/device state use native physical addresses.
//! Guest paging translates x86 linear -> x86 physical; firmware then resolves
//! that physical address to eligible RAM backing (or emulated ROM/MMIO). A fill
//! contains the final native backing page, NEVER a guest PTE copied unchanged.
//! The TLB caches the composition, x86 linear -> native guest-RAM address.
//! Its window must exclude firmware code/stack/heap, the native code cache and
//! host-device registers. It is configured by trusted firmware at initialization.
//! All native RV code remains trusted: XTREGION/XTFILL have no privilege levels,
//! and ordinary RV loads/stores bypass the window. This protects the guest lookup
//! path, NOT against arbitrary/miscompiled native code; RF banks are not domains.
//!
//! Lookup performs NO data/fetch bus access, guest page walk, A/D write, fault
//! delivery, EIP advance, or flag update. A service result is a completed native
//! instruction, NOT a native trap or an x86 #PF. rd=x0 discards the probe result
//! but still checks the encoding. Only the subsequent RV load/store touches RAM
//! and can raise a native bus fault. Bad mapping metadata is a firmware bug;
//! native access faults must not be reinterpreted as guest page faults. Reserved
//! instruction fields trap before changing the table, either flag value or GPRs.
//!
//! Typical aligned load (x31 holds -1, segment checks have already succeeded):
//! `XTLOOK t0, linear, read32; BEQ t0,x31,service; LW value,0(t0)`.
//! Service runs ordinary RV code: use the shared x86 walker to report the real
//! guest exception, or qualify/fill ordinary RAM and retry, or handle MMIO/other
//! slow cases exactly once. It must never endlessly refill an ineligible access.
//! RMW probes write intent BEFORE loading; leave guest GPRs/status uncommitted
//! until the store completes. A pointer is invocation-local and cannot survive
//! a context change, software service, invalidation, remap, or writer handoff.
//!
//! Firmware obligations (the table cannot derive these proofs from RV operands):
//! - Qualify segmentation and the guest access context, including CPL/CR0.WP,
//!   before using a hit. XTLOOK checks the data CPL tag but no segment.
//!   XLD/XSW below consume published segment/context proofs. Publish CPL via
//!   XGCTX. Flush on CR3, paging, backing/A20/overlay changes or guest
//!   replacement. XTINVAL can implement guest INVLPG even for inactive CPLs.
//! - Configure a disjoint native guest-RAM window, then fill only complete
//!   ordinary-RAM pages within it with stable native backing. Complete
//!   required page-table A/D effects first. Never speculate a write walk merely
//!   to fill the W bit; a read proof does not authorize writes. MMIO/partial RAM,
//!   unaligned accesses and complex cases use software. This is NOT Sv32.
//! - Deny W for watched guest-physical code or page-table pages. On first watch
//!   or changed write eligibility, stop guest writers and flush the WHOLE table
//!   before publication so every linear alias loses its old write permission.
//!   Refill consults the authoritative physical watch map. Native stores, page
//!   walkers, emulated DMA and other physical writers must use that protocol.
//!   No hardware snoop or SMC detector is implemented by this table.
//! - Never reuse a returned pointer across guest instruction/event boundaries
//!   without renewed qualification. Bank switches and FENCE.I do NOT flush the
//!   table: native banks are register contexts, not guest address spaces.
//!
//! The full PC interpreter's `r86chip-native` build uses XTLOOK through
//! `interp/native.rs`; the ordinary build keeps software lookup. Its batch
//! lease and software invalidation hooks enforce the proof lifetime above.
//! Selected reads and original instruction-byte fetches consume the corresponding
//! table through XLD, described below; software execute proofs supply X rights.
//! No decoded x86 bytes are stored.
//!
//! # Guest memory: different instructions, different views
//!
//! Opcode 0x5b accesses the current GUEST context; ordinary LW/SW still use
//! native addresses, including inside a guest service. No bank change occurs.
//! These instructions use a guest segment OFFSET in rs1 (no displacement).
//! Software has already applied x86 address-size wrapping to that offset.
//! Six segment proofs hold base, limit and R/W/X access rights for
//! ES=0, CS=1, SS=2, DS=3, FS=4, GS=5. They are qualified snapshots of software's
//! x86 segment state, not an independently loaded x86 descriptor table.
//!
//! | Instruction | Encoding after opcode 0x5b | Effect on a hit |
//! |---|---|---|
//! | XLD rd, rs1, segment, width | funct3=0/1/2 (8/16/32), rs2=0 | Zero-extended guest load into rd; preserves flags |
//! | XLD.R rd, rs1, rs2, width | funct3=0/1/2, funct7 bit 6=1, bits 2:0=0 | Same load, with segment number in the OLD rs2 value |
//! | XSW rs1, rs2, segment, width | funct3=4/5/6 (8/16/32), rd=0 | Store low rs2 bits; preserves flags |
//!
//! funct7 bits 2:0 select segment (0..5). Bit 3 is load-with-write-intent:
//! require R+W before reading an RMW operand. Bit 4 selects instruction fetch
//! instead of data read, legal only for a load through CS and without bit 3.
//! Bit 5 selects .C on stores: publish pending arithmetic flags WITH successful
//! store completion. On a CS/fetch load it selects .U: read unaligned original
//! instruction bytes wholly within ONE linear page. It is illegal on a data
//! load. .U has no cursor or decoded cache and never advances guest EIP. Width
//! still selects exactly 1/2/4 bytes, with the same segment limit and X proof.
//! The RTL may read one or two aligned native bus words and assemble the bytes;
//! software certifies the whole backing page as ordinary RAM, so extra lanes
//! have no guest fault or device effect. The destination changes only after all
//! required bus beats succeed, and the operation retires once. There is no
//! page walk, software execution, or internal uop sequence inside this word.
//! Bit 6 selects a register segment for loads:
//! rs2's FULL value must be 0..5, and funct7 bits 2:0 must be zero. This avoids a
//! software six-way dispatch when the x86 decoder supplies a dynamic segment.
//! Both address and segment operands are read before rd changes; rd may alias
//! either input. RMW and fetch intents work with this form too (fetch still
//! requires the selected segment to be CS). Stores cannot use bit 6: their rs2
//! already supplies data. Unsupported widths/segments and
//! incompatible operand fields are illegal before any guest checks or effects.
//! Loads into x0 still perform the access/checks; .C still commits when data=0.
//! Byte/word loads do not merge an existing x86 GPR; handlers stage/merge it.
//!
//! Additional custom-1 (0x2b) context/service operations:
//!
//! | Instruction | Encoding after opcode | Effect |
//! |---|---|---|
//! | XGCTX rs1, rs2 | funct3=5, rd=0, funct7=0 | Install access control rs1 and software context identity rs2 |
//! | XGSEG segment, rs1, rs2, rights | funct3=6, rd=segment (0..5), funct7=rights | Install base rs1 and limit rs2. 0..7 supply R/W/X bits for offsets 0..limit. 9 and 11 supply R and RW for 32-bit expand-down data, excluding CS |
//! | XGSVEC rs1 | funct3=7, rd=0, rs2=0, funct7=0 | Configure aligned native service entry; zero disables it |
//! | XGGET rd, selector | funct3=7, rs2=0, funct7=1, rs1=selector | Read service/context metadata below |
//! | XGRET rs1 | funct3=7, rd=rs2=0, funct7=2 | Leave active service; rs1=x0 retries saved native PC, otherwise jump to rs1 value |
//!
//! XGCTX control bits: PE=0, PG=1, WP=2, VM=3, CPL=5:4; other bits reserved zero.
//! First installation or a changed control/identity clears fetch entries, the
//! limited write grant and ALL six segment proofs. Data entries also expire,
//! except on a CPL-only change with PE=1 and VM=0. There a row becomes usable
//! again at its original CPL until replaced or invalidated. The same linear
//! page never supplies a proof to another CPL. Identical installation preserves
//! all proofs. Reset is unconfigured.
//! Software assigns a new identity when CR3, relevant CR4 state, A20, backing,
//! debug/alignment-check conditions or other assumptions change. The numeric
//! identity is a coherence token, NOT guest CR3 or a hardware ASID allocator.
//! Reusing it without retiring old proofs is a firmware error. XGSEG updates a
//! segment proof in the current context; the linear-address TLB remains valid.
//! Segment permission proofs must include present/type/privilege checks. Supply
//! zero rights for 16-bit expand-down, debug or alignment-check cases so they
//! cannot hit. Segment and paging bits are separate: protected paging-off RAM
//! can hit with software-filled identity/backing mappings too.
//!
//! The initial fast path requires configured PE=1, VM=0. Real/v8086 mode always
//! requests software regardless of cached entries. XLD/XSW checks in order:
//! context -> segment rights and bounds -> linear
//! natural alignment (or same-page span for fetch .U) -> TLB tag/rights.
//! With bit 3 set, offset must exceed limit and offset+size-1 must fit u32.
//! Otherwise offset+size-1 must fit the inclusive limit. Check the full range
//! before adding base, even if the linear address itself would wrap to RAM.
//! Linear = (base+offset) modulo 2^32. Both forms reject page splits BEFORE
//! reading any data. A .U miss leaves byte-by-byte page/segment fault ordering
//! to the existing software fetcher, rather than inventing a fetch exception.
//! Required rights are R for a
//! data load, W for a store, X for fetch, R|W for an RMW load, for BOTH segment
//! and page proofs. Rejection is service, never a fabricated x86 #GP/#SS/#PF.
//! Software determines exact guest fault priority/code and required A/D effects.
//!
//! A hit accesses the TLB's native RAM pointer. All native bus checks complete
//! before publishing a load destination or .C flags. A native bus error means
//! broken firmware/backing, returns LoadAccess/StoreAccess with the NATIVE bad
//! address, and is not retried as a guest miss. A failing .U reports its original
//! effective native byte address even when only the second bus beat fails.
//! There is no hardware page walk,
//! MMIO access, hidden instruction stream, guest EIP/time advance or general
//! multi-register commit. The initial hardware may take extra bus cycles; the
//! functional ISS makes no CPI promise.
//!
//! A service completes the native word as a redirect to XGSVEC, with no data
//! access, GPR/flag modification, or bank switch. Record native retry PC, original
//! guest offset, instruction word and reason: 1=context, 2=segment, 3=alignment/page span,
//! 4=TLB. XGGET selectors 0..7 read those four values, current control, identity,
//! service vector, and active-service (0/1), respectively. All reset to zero.
//! With no vector or an already-active service, stop with native GuestService
//! (debug cause 12, value=guest offset), preserving any older service record.
//! This diagnoses missing/nested service handling, not a guest exception.
//!
//! The handler executes ordinary RV code on the SAME RF bank. It must preserve
//! native live registers before calling Rust. Qualified RAM may be filled then
//! XGRET x0 retries the original native word; a completed software guest access
//! or delivered exception instead resumes an explicit interpreter continuation.
//! XGRET requires active service and validates four-byte target alignment before
//! clearing active. An aligned inaccessible target faults on its next fetch.
//! Service records remain readable after return. Software preserves/discards
//! pending flags explicitly; neither a miss nor XGRET rolls back previous RV
//! words. Native side effects must already represent a recoverable guest boundary.
//!
//! The single PC interpreter's native build uses XLD and an in-place miss
//! continuation in `interp/native.rs`. Its byte fetcher uses CS/X; immediate
//! and displacement fetches use .U for words/dwords. The same leaf also serves
//! the existing fast ModR/M address decoder; it does not require a software
//! cursor refreshed by a previous byte miss. Software fetch-cache invalidation
//! also retires hardware proofs.
//! Each hit reads current guest bytes; no decoded instructions are retained.
//! Rejected accesses continue in the shared software helpers. Data fills and
//! fetch fills publish independently; firmware does not merge their rights.
//! Its stores retain the shared software
//! write hooks; this consumer does not issue XSW. Ordinary trusted RV accesses
//! can still reach all native RAM; guest instructions are not a
//! sandbox for arbitrary native code. Guest mode changes must publish XGCTX and
//! segment proofs BEFORE the next guest access. The hardware cannot observe a
//! write to a Rust Cpu field unless firmware performs this synchronization.
//!
//! # Bounded address calculation: custom-3 (opcode 0x7b)
//!
//! These three words calculate a 32-bit x86 memory operand's OFFSET and default
//! segment, without executing an x86 opcode. The caller fetched ModR/M and selected
//! 32-bit addressing. Software still applies segment overrides and performs
//! the operand access, exceptions, EIP/time accounting and architectural commit.
//! `ea_tests.rs` exercises the contract; Chisel's bounded `Ea32` data sequencer
//! implements it in the existing execute slot. Functional steps are not cycles.
//!
//! | Instruction | Encoding after opcode | Effect |
//! |---|---|---|
//! | XEAREGS rs1 | funct3=2, rd=rs2=funct7=0 | Set native address of eight little-endian u32 GPRs in EAX..EDI order; reset EAINFO to -1 |
//! | XEA32 rd, rs1, rs2 | funct3=0, funct7=0 | rs1=raw ModR/M byte, rs2=CS offset immediately after it; on success rd=offset, EAINFO=(consumed_bytes<<1)|default_SS |
//! | XWEA16 / XWEA32 | funct3=0, funct7=2 / 3 | Same inputs and outputs, bank 0 only. Read code through the interpreter cursor |
//! | XEAINFO rd | funct3=1, rs1=rs2=funct7=0 | Read EAINFO; -1 means software continuation, otherwise length=0..5 and SS=0/1 |
//!
//! XEAREGS accepts aligned native bases <= 0xffffffe0; it performs no read.
//! Reset leaves the base UNCONFIGURED, not a pointer to native page zero. It
//! refers to the interpreter's actual software register array, not a copied
//! bank or a Rust Cpu layout. Each XEA32 reads the required current array slots
//! with ordinary NATIVE addresses. Ordinary RV stores immediately affect them.
//! Firmware must republish this pointer when its Cpu moves; a batch lease does
//! so at entry. No memory ownership or native privilege is inferred from it.
//!
//! All three reject reserved fields, rs1>255 and ModR/M.mod=3 as illegal BEFORE
//! checking context or accessing data. XEA32 requires a configured
//! array and published PE=1, VM=0; otherwise EAINFO=-1, rd unchanged. A needed
//! SIB and signed disp8 or wrapping disp32 are read from original GUEST code
//! bytes using CS/X proofs, never native addresses. All consumed code bytes
//! must fit one linear 4 KiB page and CS's inclusive limit; no page/segment wrap
//! is accelerated. The same software fetch/walker handles every rejection.
//! Zero consumed bytes require no CS/X proof. Guest data permissions are never
//! used for code. No guest operand memory is accessed here.
//!
//! XWEA16/32 require the same configured array but work in any x86 mode.
//! Each needed code byte must be in the current XWBASE/XWLEN span and
//! the native page containing rs2+bias. Reject native zero and devices.
//! Zero consumed bytes need no cursor. XWEA32 uses the same SIB rules
//! as XEA32. XWEA16 maps r/m 0..7 to BX+SI, BX+DI, BP+SI, BP+DI, SI,
//! DI, BP, BX. A BP base selects SS. Mod 00 r/m 6 has no base and uses
//! a direct disp16 and DS. Mod 01 adds signed disp8, mod 10 adds disp16.
//! Return the low 16 bits zero-extended. Both forms share the fault,
//! rejection and publication rules below and leave the cursor intact.
//!
//! Check/fetch required code bytes first (SIB, then displacement), then read
//! native base/index GPRs. ESP is never an index; absent base in mod=0/rm=5 or
//! SIB.base=5 contributes zero and selects DS. A present EBP or ESP base selects
//! SS even with a nonzero index; an EBP INDEX alone does not. Compute base +
//! (index << scale) + displacement modulo 2^32. Index scale is 0..3.
//! The software POP-memory helper with an ESP override does not use XEA32.
//!
//! At most three code-bus beats and two GPR reads are needed, all ordinary RAM.
//! This fixed operation has no instruction stream, decoder cache, page walk,
//! store or x86 execution loop. Failed qualification retires once with
//! EAINFO=-1 and unchanged rd, flags, GPR array and service record. Already read
//! code bytes have no device effects. Native bus faults instead trap at the
//! ORIGINAL failing read address and preserve both rd and previous EAINFO.
//! They are firmware/backing bugs, never guest misses. rd=x0 still checks/reads;
//! rd may alias either RV input. Success publishes rd and EAINFO together.
//! The scratch EAINFO is shared by RF banks; consume it in the same inline-asm
//! primitive, not across arbitrary Rust calls. No guest EIP is held in hardware.
//!
//! # Translator words
//!
//! These serve generated code for 32-bit x86 code segments. They add no new
//! guest state model: segment and page proofs, status and banks are the ones
//! defined above. Exact decoding is in the opcode arms of `step`.
//!
//! | Instruction | Encoding | Effect |
//! |---|---|---|
//! | XLDD rd, imm(rs1) | opcode 0x07 (DS) or 0x47 (SS), I-type | Guest load at offset rs1+imm. funct3 0/1 sign-extend byte/word, 2 dword, 4/5 zero-extend byte/word, 3/6/7 dword/byte/word with write intent (R and W proofs) |
//! | XSWD rs2, imm(rs1) | opcode 0x27 (DS) or 0x77 (SS), S-type, funct3 0/1/2 | Guest store of the low 8/16/32 bits of rs2 at offset rs1+imm |
//! | XSWD.U rs2, imm(rs1) | same, funct3 4/5/6 | Same store; on success also rs1 = rs1+imm (PUSH with imm = -size). rs2 is read before the update |
//! | XALUI rd, rs1, imm | opcode 0x1b, I-type, funct3 = XALU kind 0..6 | Dword XALU.C with a sign-extended immediate; rd=x0 gives CMP/TEST |
//! | XINC/XDEC rd, rs1 | opcode 0x1b, funct3 7, imm 1 or -1 | Dword ADD/SUB of one, committed, CF preserved; other immediates are illegal |
//! | XSH rd, rs1, count | opcode 0x3b, funct3 0..4 = SHL/SHR/SAR/ROL/ROR, funct7 = 2 * XALU lane + immediate bit, upper bits zero | Shift or rotate that lane of rs1 by rs2 value or field (immediate) & 31, copying all other bits of rs1. Zero copies rs1 and changes no status |
//! | XSH RCL/RCR | opcode 0x3b, funct3 5/6, immediate count 1 only, same lanes | Rotate that lane by one through committed CF. Other count encodings are illegal |
//! | XSHD rd, rs1, rs2 | bank 1 only, opcode 0x3b, funct3 7, bit 25 zero, bit 26 right, bits 31:27 count | Shift dword rs1 left or right, shifting in bits from rs2. A zero count field selects bank-1 x9 bits 4:0 (CL). Zero effective count copies rs1 and preserves both status values |
//! | XPUSHRET rs2, off(rs1) | opcode 0x77, funct3 7, S-type | Store dword rs2 at rs1-4 through SS; on success rs1 = rs1-4 and the return stack receives (rs2, PC + 4*off). The S-immediate is that signed word offset, not a displacement |
//! | XJT rs1 | opcode 0x6b, funct3 0, rd=0, imm12=0 | Jump to the native target filled for guest EIP rs1 and the current CPL. Continue at PC+4 on a miss |
//! | XJT.R rs1 | same, imm12=1 | Pop the return stack if it is not empty; when the popped EIP equals rs1 jump to its native address, otherwise behave as XJT |
//! | XJTFILL rs1, rs2 | funct3 1, rd=0, funct7=0 | Replace the indexed row with guest EIP rs1, current CPL and native target rs2 (four-byte aligned) |
//! | XJTINV rs1 | funct3 2, rd=0, imm12=0 | Empty the row rs1 indexes, whatever EIP it holds |
//! | XJTPAGE rs1 | funct3 2, rd=0, imm12=1 | Empty all rows with EIP[16:12] equal to rs1[16:12], across all CPLs |
//! | XJTFLUSH | funct3 3, rd=rs1=0, imm12=0 | Empty the jump table and clear its 32 page counters |
//! | XTICK n | funct3 4, rd=rs1=0, imm12=n unsigned | Bank 1 only. If the guest budget is at least n, subtract n. Otherwise leave bank 1 as XLEAVE does, with reason 0xfff and THIS word's PC recorded; the budget is unchanged |
//! | XTSET rs1 | funct3 5, rd=0, imm12=0 | Guest budget = rs1 |
//! | XTGET rd | funct3 6, rs1=0, imm12=0 | rd = guest budget |
//!
//! ## Bank-1 guest words
//!
//! GLD (bits 1:0 = 01) names a container x8 + bits 9:7. Bits 11:10 select
//! the XALU lane. Bit 6 selects DS (0) or SS (1). The base is register
//! {bit 19, bits 17:15}, including x0. When bit 18 is clear add signed
//! {31:20,14:12}. When set, add signed 31:22 and the value in register
//! x8 + bits 14:12 scaled by 1 << bits 21:20. All operands are old
//! values. Offset arithmetic wraps at 32 bits.
//! Qualify a read of the lane width with the XLDD rules, including service
//! at this word with the fully formed offset. On success bits 4:2 select
//! XALU.C kind 0..6 with the loaded value on the right, or 7 for MOV into
//! just the selected lane preserving both status values. Bit 5 suppresses
//! writeback for TEST (4) and CMP (5) only. Other uses of bit 5 and use
//! outside bank 1 are illegal before memory access. Rejection changes
//! neither the container nor arithmetic status.
//!
//! GLINK (bits 1:0 = 10) branches on committed x86 condition 19:15
//! (16 means always). Values above 16 and use outside bank 1 are illegal.
//! The signed word displacement {31:20,14:12,6:2} from this PC names the
//! first body word, immediately after the destination XTICK. If taken,
//! reserve 1 + bits 11:7 guest instructions. Failure leaves bank 1 exactly
//! as expiry at that destination XTICK (saved PC = body - 4), without
//! decrementing the budget. An untaken link falls through without charge.
//! Firmware qualifies the entire block and its length before linking.
//! As for JAL, an instruction access fault occurs on the subsequent fetch.
//!
//! GCMP (bits 1:0 = 00, word nonzero) compares and branches in bank 1.
//! Commit XALU.C SUB status without writing a GPR. Lane 13:12 selects
//! the left operand in x8 + bits 17:15. Take the low lane of the right
//! register named by bits 23:20 (4..7 select x20..23, others unchanged).
//! Test the new flags for cc = 2 + bits 19:18 (B, AE, E, NE). On a taken
//! edge, add signed word offset {31:24,14,6:2} to this PC and charge
//! bits 11:7 as in GLINK. Zero charges nothing and can reach a local
//! exit stub. An expired charge leaves with the comparison committed.
//! An untaken edge keeps the new status and falls through at no charge.
//!
//! XLDD/XSWD apply the XLD/XSW checks in the same order, with two differences.
//! The offset is (rs1+imm) modulo 2^32, and it is the value a service records.
//! An access need not be naturally aligned: it must lie inside one linear
//! 4 KiB page, otherwise the service reason is 3. No fetch, .C or
//! register-segment form exists; other segments use XLD/XSW. A store to the
//! address of a write-intent load that hit cannot request service, provided no
//! table, context or segment word ran in between, so XALUI or XALU.C may
//! commit status between them.
//!
//! Shift status follows the shared interpreter. SHL/SHR/SAR define CF (last bit
//! shifted out), PF/ZF/SF from the result, clear AF, and set OF to CF xor the
//! result sign (SHL), the operand sign when the count is one (SHR) or zero
//! (SAR). ROL/ROR replace CF and OF only. CF is the result low bit (ROL) or
//! sign (ROR). OF is sign xor CF (ROL) or the xor of the top two bits (ROR).
//! All positions are relative to the selected lane. Nonzero whole turns set
//! rotate flags. Shifting past the width shifts out zeros or the SAR sign.
//! RCL and RCR shift in CF at the vacated end and set CF to the old top
//! or bottom bit respectively. OF follows ROL or ROR. Other flags survive.
//! XSHD takes all inputs before writing rd. For left, take the top dword
//! of {rs1,rs2} shifted left. For right, take the bottom dword of {rs2,rs1}
//! shifted right. CF is the last bit out of rs1. PF, ZF and SF describe
//! the result. Preserve AF and, except for count one, OF. At count one
//! OF reports a sign change. Nonzero counts publish both status values.
//!
//! The jump table has 2048 direct-mapped rows indexed by EIP bits 10:0.
//! Tags require the full EIP and exact published CPL (zero before XGCTX).
//! It is shared by both banks and resets empty. XGCTX does not evict rows.
//! Software must invalidate all affected rows, including inactive CPLs,
//! when code is retired or CS, address space or backing assumptions change.
//!
//! The return stack holds the newest eight XPUSHRET records; a ninth drops the
//! oldest. XJTINV, XJTPAGE, XJTFLUSH and any changed XGCTX empty it.
//! Each XJTPAGE increments the selected eight-bit counter, initially zero.
//! On overflow it performs XJTFLUSH, including the other page counters.
//! A record promises that its native
//! address is an entry for its EIP for as long as the record can be popped:
//! emit the return block (or a stub that leaves with that EIP) at the recorded
//! address and empty the stack with the jump table. A serviced XPUSHRET
//! records nothing until its retry succeeds.
//!
//! # Execution environment and boundaries
//!
//! One hart owns a flat, byte-addressed physical RAM. Native accesses do not
//! perform x86 segmentation, paging, MMIO or privilege checks: the RV firmware
//! implements those for its x86 guest. There are no native CSRs, trap vectors,
//! interrupt delivery, atomics or floating-point instructions in this model.
//! Unsupported instruction forms return IllegalInstruction, not a service or
//! an implicit software implementation. ECALL/EBREAK return to the harness.
//!
//! Both register banks execute the same RV instructions and share PC and RAM.
//! Bank 0 is used for the software runtime and bank 1 for generated code by
//! convention; they are not different privilege levels or concurrently running
//! CPUs. Banking preserves native registers, not a rollback copy of x86 state.
//! Completing an RV word does not by itself commit an entire x86 instruction.
//!
//! For example, bank 0 can execute `XWRITE x5, x10`, then `XENTER x11`:
//! the parked bank receives bank-0 x10 in its x5; x11 supplies the native entry
//! address from bank 0. At that entry, `ADDI x5, x5, 1` modifies bank-1 x5.
//! `XLEAVE 7` restores bank 0 and resumes just after XENTER. `XREAD x12, x5`
//! retrieves the modified parked value into bank-0 x12; bank-0 x5/x10/x11
//! retain their own previous values. There is no implicit transfer of x86 state.
//!
//! This is a functional reference, not a pipeline/cache timing model. In
//! particular, the small fetched-word table only makes FENCE.I publication
//! testable. Its capacity and collisions impose no hardware cache geometry.
//! The harness reports native instruction attempts separately from x86 work;
//! neither count is a hardware clock count.
use super::memory::Memory;

#[path = "tlb_stats.rs"]
pub mod tlb_stats;
#[cfg(feature = "r86chip-iss-xnext")]
#[path = "xnext_stats.rs"]
pub mod xnext_stats;

/// Arithmetic status only; EFLAGS control/system/reserved bits belong to software.
const STATUS_MASK: u32 = 0x8d5;
const DATA_ROWS: usize = 1024;
const FETCH_ROWS: usize = 4;
const JUMP_ROWS: usize = 2048;

#[cfg(test)]
#[path = "flags_tests.rs"]
mod flags_tests;

#[cfg(test)]
#[path = "tlb_tests.rs"]
mod tlb_tests;

#[cfg(test)]
#[path = "guest_memory_tests.rs"]
mod guest_memory_tests;

#[cfg(test)]
#[path = "ea_tests.rs"]
mod ea_tests;

#[cfg(test)]
#[path = "jit_isa_tests.rs"]
mod jit_isa_tests;

#[cfg(test)]
#[path = "xlate_tests.rs"]
mod xlate_tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GuestSegment {
    base: u32,
    limit: u32,
    rights: u32,
}

/// One software-qualified 4 KiB mapping. Store the full linear page in the ISS
/// for readability; the selected table's low VPN bits form the hardware index.
/// `None` is invalid. No entry payload is observable before a completed fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GuestMapping {
    linear_page: u32,
    native_page: u32,
    rights: u32,
    cpl: u32,
}

/// One guest access as XLD/XSW/XLDD/XSWD decode it. `span` selects the
/// same-page rule; otherwise the linear address must be naturally aligned.
#[derive(Clone, Copy)]
struct GuestAccess {
    offset: u32,
    segment: usize,
    bytes: u32,
    store: bool,
    rmw: bool,
    fetch: bool,
    span: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Native execution outcomes. The enum's Rust discriminants are not a wire ABI;
/// the RTL trap port maps these meanings to RISC-V cause numbers.
pub enum Cause {
    /// Current fetch PC or a taken control-transfer target is not 4-byte aligned.
    InstructionMisaligned,
    /// The aligned instruction word is not wholly inside native physical RAM.
    InstructionAccess,
    /// Unsupported opcode, reserved operands, or an operation illegal in this bank.
    IllegalInstruction,
    /// Misaligned halfword/word load touching the native device region.
    LoadMisaligned,
    /// Load outside the available backing. Loads into x0 still perform checks.
    LoadAccess,
    /// Misaligned halfword/word store touching the native device region.
    StoreMisaligned,
    /// Store outside the available backing. No partial store is permitted.
    StoreAccess,
    /// Exact ECALL word; firmware-to-harness stop, with PC left on ECALL.
    Ecall,
    /// Exact EBREAK word; firmware-to-harness stop, with PC left on EBREAK.
    Breakpoint,
    /// Guest-memory software service is unconfigured or nested. Not x86 #PF.
    GuestService,
    /// Harness budget expired between words. Not an architectural exception.
    StepLimit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trap {
    /// Faulting instruction address. For StepLimit, the next instruction to run.
    pub pc: u32,
    pub cause: Cause,
    /// Bad address for address faults, the fetched word for IllegalInstruction,
    /// guest offset for GuestService, and zero for ECALL, EBREAK or StepLimit.
    /// A bad branch target therefore
    /// appears in `value`, while `pc` still identifies the branch/jump itself.
    pub value: u32,
}

/// One native execution context plus a parked register bank.
///
/// Successful instructions update the active registers and PC; native faults
/// leave architectural destinations untouched. Fetch-cache entries and diagnostic
/// counters may change on a fault, since neither is a committed guest result.
/// The harness stops on a returned trap; the ISS does not vector, switch banks
/// or reinterpret a failing native instruction on its behalf.
pub struct Core {
    one_bank: bool,
    /// Active x0..x31. Instruction writes to x0 are discarded. Harness code may
    /// initialize GPRs directly, but must preserve x[0] == 0 in legal states.
    pub x: [u32; 32],
    /// Byte address of the next native instruction, never guest x86 CS:EIP.
    pub pc: u32,
    /// Words fetched and attempted by the native decoder, including the word
    /// that returns a trap. A fault before fetch does not increment this count.
    /// Thus a terminal EBREAK adds one attempt but no RTL retirement.
    pub host_steps: u64,
    /// Completed native words, including guest-service redirects but excluding
    /// native faults. Keep distinct from x86 retirement and instruction attempts.
    pub retired_steps: u64,
    /// Retired primitive observations for firmware coverage. Not architectural
    /// state/CSRs and not synthesized counters; RTL's testbench counts retire.
    pub xalu_ops: u64,
    pub tlb_lookups: u64,
    pub tlb_hits: u64,
    pub tlb_fills: u64,
    pub xld_ops: u64,
    pub xld_hits: u64,
    pub xea_ops: u64,
    pub xea_hits: u64,
    /// Optional host-only miss/replacement attribution. Encoding-valid attempts
    /// include native faults; unlike the counters above these are not retirements.
    pub tlb_stats: Option<Box<tlb_stats::TlbStats>>,
    /// Host-only observations from the first XNEXT, never used to select a PC.
    #[cfg(feature = "r86chip-iss-xnext")]
    pub xnext_stats: Option<Box<xnext_stats::Stats>>,
    /// Completed FENCE.I operations; diagnostic only, not a CSR.
    pub fences: u64,
    /// Successful bank-0-to-bank-1 entries, for checking that emitted code ran.
    pub bank_enters: u64,
    /// false = bank 0 active, true = bank 1 active. Not an ISA decode-mode bit.
    bank: bool,
    /// The other bank's x0..x31. Swapping arrays models selecting another RF
    /// bank; it does not prescribe a hardware register-copy loop or its latency.
    inactive: [u32; 32],
    /// Most recent XLEAVE reason or 0xfff on budget expiry, initially zero.
    bank_reason: u32,
    /// Continuation after XLEAVE or the unexecuted XTICK, initially zero.
    bank_pc: u32,
    /// Bank 0's continuation after XENTER. Only one continuation exists;
    /// nested entry is illegal rather than overwriting the suspended runtime.
    return_pc: u32,
    /// Guest arithmetic status visible to XFGET/XCOND and carry consumers.
    /// Shared between native banks; no automatic frame load/export on a switch.
    flags: u32,
    /// XALU's proposed arithmetic status. Publish with XFCOMMIT or discard with
    /// XFLOAD/XLEAVE. Native faults preserve both values for diagnosis/recovery.
    pending_flags: u32,
    /// Software-filled data table; ordinary RV fetches/loads/stores never use
    /// either guest table. Native bank switches preserve both tables.
    guest_dtlb: Box<[Option<GuestMapping>]>,
    /// Guest linear bits 31:6 for the last data fill's limited write proof.
    guest_write_line: Option<u32>,
    /// Execute-only translation capacity, not cached x86 bytes or decoded code.
    guest_itlb: [Option<GuestMapping>; FETCH_ROWS],
    /// Native [base,limit) aperture for table fills, page aligned and nonwrapping.
    /// Initially empty. It constrains guest lookups, not trusted native accesses.
    guest_region: (u32, u32),
    /// Current software-published x86 access assumptions. No native RV mode.
    guest_context: Option<(u32, u32)>,
    guest_segments: [GuestSegment; 6],
    /// Same-bank software service: retry PC, original offset, word, reason.
    guest_service: [u32; 4],
    guest_service_vector: u32,
    guest_service_active: bool,
    /// Native software GPR array; no copied guest registers or bank ownership.
    ea_regs: Option<u32>,
    /// Scratch result metadata; -1 means the latest legal XEA32 needs software.
    ea_info: u32,
    /// Bank-0 bounded pointer arithmetic. First offset, native address bias
    /// and count. A zero count disables all widths, including at reset.
    window: (u32, u32, u32),
    window_default16: bool,
    saved_windows: [Option<(u32, u32, u32, bool)>; 16],
    /// (guest EIP, native target, CPL).
    jump_table: Box<[Option<(u32, u32, u32, u8)>; JUMP_ROWS]>,
    jump_pages: [u8; 32],
    /// Guest instruction budget consumed by XTICK and taken links.
    tick: u32,
    /// XPUSHRET records, oldest first: (return EIP, native entry).
    return_stack: Vec<(u32, u32)>,
    // Word-fetch cache deliberately exposes stale instruction visibility until
    // FENCE.I. This is not a model of the proposed RTL's line geometry/timing.
    fetched: [Option<(u32, u32)>; 256],
}
impl Core {
    /// Construct the current banked ISA at `pc`, with bank 0 active, empty fetch
    /// state and zero control metadata. Both RF arrays start at zero here for
    /// deterministic host setup. Actual RTL RAM is not reset: portable firmware
    /// and ISS/RTL comparisons must initialize every GPR they use, except x0.
    /// Entry alignment/access is checked by the first fetch, not this constructor.
    pub fn new(pc: u32) -> Self {
        Self::with_banks(pc, false)
    }

    /// Interpreter firmware has neither a parked bank nor translated links.
    pub fn one_bank(pc: u32) -> Self {
        Self::with_banks(pc, true)
    }

    fn with_banks(pc: u32, one_bank: bool) -> Self {
        Self {
            one_bank,
            x: [0; 32],
            pc,
            host_steps: 0,
            retired_steps: 0,
            xalu_ops: 0,
            tlb_lookups: 0,
            tlb_hits: 0,
            tlb_fills: 0,
            xld_ops: 0,
            xld_hits: 0,
            xea_ops: 0,
            xea_hits: 0,
            tlb_stats: None,
            #[cfg(feature = "r86chip-iss-xnext")]
            xnext_stats: None,
            fences: 0,
            bank_enters: 0,
            bank: false,
            inactive: [0; 32],
            bank_reason: 0,
            bank_pc: 0,
            return_pc: 0,
            flags: 0,
            pending_flags: 0,
            guest_dtlb: vec![None; if one_bank { 512 } else { DATA_ROWS }].into_boxed_slice(),
            guest_write_line: None,
            guest_itlb: [None; FETCH_ROWS],
            guest_region: (0, 0),
            guest_context: None,
            guest_segments: [GuestSegment::default(); 6],
            guest_service: [0; 4],
            guest_service_vector: 0,
            guest_service_active: false,
            ea_regs: None,
            ea_info: u32::MAX,
            window: (0, 0, 0),
            window_default16: false,
            saved_windows: [None; 16],
            jump_table: Box::new([None; JUMP_ROWS]),
            jump_pages: [0; 32],
            tick: 0,
            return_stack: Vec::new(),
            fetched: [None; 256],
        }
    }

    fn trap(&self, cause: Cause, value: u32) -> Trap {
        Trap {
            pc: self.pc,
            cause,
            value,
        }
    }
    fn guest_cpl(&self) -> u32 {
        self.guest_context.unwrap_or_default().0 >> 4
    }
    /// Return the indexed row with its rights for this span. The caller
    /// still checks tag, alignment and required rights.
    fn guest_mapping(&self, linear: u32, fetch: bool, bytes: u32) -> Option<GuestMapping> {
        let table: &[_] = if fetch {
            &self.guest_itlb
        } else {
            &self.guest_dtlb[..]
        };
        let mut entry = table[(linear >> 12) as usize & (table.len() - 1)]?;
        if !fetch && entry.cpl != self.guest_cpl() {
            return None;
        }
        if !fetch && self.guest_write_line == Some(linear >> 6) && (linear & 63) + bytes <= 64 {
            entry.rights |= 2;
        }
        Some(entry)
    }

    fn invalidate_guest_mappings(&mut self, diagnostic_kind: usize, keep_data: bool) {
        if let Some(stats) = &mut self.tlb_stats {
            let mut removed = self.guest_itlb.iter().flatten().count();
            if !keep_data {
                removed += self.guest_dtlb.iter().flatten().count();
            }
            stats.invalidate(diagnostic_kind, removed);
        }
        if !keep_data {
            self.guest_dtlb.fill(None);
        }
        self.guest_write_line = None;
        self.guest_itlb.fill(None);
    }
    /// Qualify one guest access: the native byte address, or the service reason.
    fn guest_qualify(&mut self, g: GuestAccess) -> Result<u32, u32> {
        self.guest_pointer(g, false)
    }

    fn guest_pointer(&mut self, g: GuestAccess, probe: bool) -> Result<u32, u32> {
        let required = if g.store {
            2
        } else if g.fetch {
            4
        } else if g.rmw {
            3
        } else {
            1
        };
        let seg = self.guest_segments[g.segment];
        let linear = seg.base.wrapping_add(g.offset);
        let entry = self.guest_mapping(linear, g.fetch, g.bytes);
        let bad_span = if g.span {
            (linear & 0xfff) + g.bytes > 4096
        } else {
            linear & (g.bytes - 1) != 0
        };
        let last = u64::from(g.offset) + u64::from(g.bytes) - 1;
        let in_bounds = if seg.rights & 8 != 0 {
            g.offset > seg.limit && last <= u64::from(u32::MAX)
        } else {
            last <= u64::from(seg.limit)
        };
        let reason = if !self
            .guest_context
            .is_some_and(|(ctl, _)| probe || ctl & 9 == 1)
        {
            1
        } else if seg.rights & required != required || !in_bounds {
            2
        } else if bad_span {
            3
        } else if !entry
            .is_some_and(|e| e.linear_page == linear & !0xfff && e.rights & required == required)
        {
            4
        } else {
            0
        };
        if let Some(stats) = &mut self.tlb_stats {
            let intent = if g.store {
                1
            } else if g.fetch {
                2
            } else if g.rmw {
                3
            } else {
                0
            };
            stats.probe(true, intent, entry, linear, reason);
        }
        if reason != 0 {
            return Err(reason);
        }
        Ok(entry.unwrap().native_page | (linear & 0xfff))
    }

    /// Enter the same-bank service and return its entry, or stop when no
    /// service can run. The word completes as a redirect with no data access.
    fn guest_service(&mut self, word: u32, offset: u32, reason: u32) -> Result<u32, Trap> {
        if self.guest_service_vector == 0 || self.guest_service_active {
            return Err(self.trap(Cause::GuestService, offset));
        }
        self.guest_service = [self.pc, offset, word, reason];
        self.guest_service_active = true;
        Ok(self.guest_service_vector)
    }

    /// Charge a complete block or leave with its unexecuted XTICK PC.
    fn reserve(&mut self, tick_pc: u32, count: u32) -> u32 {
        if self.tick >= count {
            self.tick -= count;
            return tick_pc.wrapping_add(4);
        }
        self.pending_flags = self.flags;
        self.bank_reason = 0xfff;
        self.bank_pc = tick_pc;
        self.bank = false;
        core::mem::swap(&mut self.x, &mut self.inactive);
        self.return_pc
    }

    /// Stopped-hart observation for native ISS/RTL comparisons. Return physical
    /// bank order, independent of which bank happens to be active. This is not
    /// an instruction, a new guest register mapping or a hardware read port.
    pub fn register_banks(&self) -> [[u32; 32]; 2] {
        if self.bank {
            [self.inactive, self.x]
        } else {
            [self.x, self.inactive]
        }
    }
    /// Check a complete native access before any read/write. Callers have already
    /// decoded a width of 1, 2 or 4 bytes and formed a wrapping 32-bit address.
    /// Never split a device operation, including at the RAM/device boundary.
    fn address(&self, m: &Memory, addr: u32, bytes: u32, store: bool) -> Result<(), Trap> {
        if addr & (bytes - 1) != 0 && addr > 0x8000_0000 - bytes {
            return Err(self.trap(
                if store {
                    Cause::StoreMisaligned
                } else {
                    Cause::LoadMisaligned
                },
                addr,
            ));
        }
        self.address_range(m, addr, bytes, store)
    }
    /// Native backing validity, after the instruction-specific alignment/span
    /// rule. The widened end cannot wrap into low RAM.
    /// A failed multi-beat load reports its ORIGINAL effective native address
    /// and leaves rd unchanged. Backing is side-effect-free ordinary RAM.
    fn address_range(&self, m: &Memory, addr: u32, bytes: u32, store: bool) -> Result<(), Trap> {
        if addr as u64 + bytes as u64 > m.ram.len() as u64 {
            return Err(self.trap(
                if store {
                    Cause::StoreAccess
                } else {
                    Cause::LoadAccess
                },
                addr,
            ));
        }
        Ok(())
    }
    /// Qualified raw bytes for ONE EA operation. `start` pins the whole span
    /// to its first code page, even if an individually valid disp32 would lie
    /// on the following page. A miss has no architectural guest-fault meaning.
    fn ea_code(
        &self,
        m: &Memory,
        start: u32,
        offset: u32,
        bytes: u32,
    ) -> Result<Option<u32>, Trap> {
        let cs = self.guest_segments[1];
        let linear = cs.base.wrapping_add(offset);
        let first_linear = cs.base.wrapping_add(start);
        if cs.rights & 4 == 0
            || offset < start
            || u64::from(offset) + u64::from(bytes) - 1 > u64::from(cs.limit)
            || linear & !4095 != first_linear & !4095
            || (linear & 4095) + bytes > 4096
        {
            return Ok(None);
        }
        let Some(entry) = self
            .guest_mapping(linear, true, bytes)
            .filter(|e| e.linear_page == linear & !4095 && e.rights & 4 != 0)
        else {
            return Ok(None);
        };
        let native = entry.native_page | (linear & 4095);
        self.address_range(m, native, bytes, false)?;
        Ok(Some(m.read(native, (bytes * 8) as u8)))
    }

    /// ModR/M validity is checked by the instruction arm before this helper.
    /// Stage every output locally: even a fault on the second GPR read leaves
    /// both architectural results unchanged. No x86 instruction is executed.
    fn effective_address(
        &self,
        m: &Memory,
        modrm: u32,
        start: u32,
        form: u32,
    ) -> Result<Option<(u32, u32)>, Trap> {
        let Some(regs) = self.ea_regs else {
            return Ok(None);
        };
        if form == 0 && !self.guest_context.is_some_and(|(ctl, _)| ctl & 9 == 1) {
            return Ok(None);
        }
        let code = |pos: u32, bytes: u32| {
            if form == 0 {
                return self.ea_code(m, start, start.wrapping_add(pos), bytes);
            }
            let (first, bias, len) = self.window;
            let addr = start.wrapping_add(bias);
            if addr == 0
                || addr >= 0x8000_0000
                || pos + bytes > len
                || start.wrapping_sub(first) > len - pos - bytes
                || (addr & 4095) + pos + bytes > 4096
            {
                return Ok(None);
            }
            self.address_range(m, addr + pos, bytes, false)?;
            Ok(Some(m.read(addr + pos, (bytes * 8) as u8)))
        };
        let narrow = form == 2;
        let mode = modrm >> 6;
        let rm = modrm & 7;
        let mut consumed: u32 = 0;
        let mut base = Some(rm);
        let mut index = None;
        let mut scale = 0;
        if narrow {
            base = if mode == 0 && rm == 6 {
                None
            } else {
                Some([3, 3, 5, 5, 6, 7, 5, 3][rm as usize])
            };
            if rm < 4 {
                index = Some(6 + (rm & 1));
            }
        } else if rm == 4 {
            let Some(sib) = code(0, 1)? else {
                return Ok(None);
            };
            consumed = 1;
            base = Some(sib & 7);
            let reg = (sib >> 3) & 7;
            if reg != 4 {
                index = Some(reg);
            }
            scale = sib >> 6;
        }
        if !narrow && mode == 0 && base == Some(5) {
            base = None;
        }
        let bytes = if mode == 1 {
            1
        } else if mode == 2 || base.is_none() {
            if narrow { 2 } else { 4 }
        } else {
            0
        };
        let disp = if bytes != 0 {
            let Some(value) = code(consumed, bytes)? else {
                return Ok(None);
            };
            consumed += bytes;
            if bytes == 1 {
                value as i8 as i32 as u32
            } else {
                value
            }
        } else {
            0
        };
        let mut offset = disp;
        if let Some(reg) = base {
            let native = regs + reg * 4;
            self.address(m, native, 4, false)?;
            offset = offset.wrapping_add(m.read(native, 32));
        }
        if let Some(reg) = index {
            let native = regs + reg * 4;
            self.address(m, native, 4, false)?;
            offset = offset.wrapping_add(m.read(native, 32) << scale);
        }
        if narrow {
            offset &= 0xffff;
        }
        let default_ss = base == Some(4) || base == Some(5);
        Ok(Some((offset, (consumed << 1) | u32::from(default_ss))))
    }

    /// Fresh native bytes within an authorized cursor. The miss sentinel
    /// cannot equal a zero-extended byte or a packed opcode descriptor.
    #[inline]
    fn window_bytes(&self, m: &Memory, eip: u32, opcode: bool) -> Result<u32, Trap> {
        let (first, bias, len) = self.window;
        let offset = eip.wrapping_sub(first);
        let addr = eip.wrapping_add(bias);
        if offset >= len || addr == 0 || addr >= 0x8000_0000 {
            return Ok(u32::MAX);
        }
        let available = if opcode {
            (len - offset).min(32 - (addr & 31)).min(3)
        } else {
            1
        };
        if u64::from(addr) + u64::from(available) > m.ram.len() as u64 {
            return Err(self.trap(Cause::LoadAccess, addr));
        }
        let mut bytes = m.read(addr, (available * 8) as u8);
        if !opcode {
            return Ok(bytes);
        }
        let mut overrides = 0;
        let mut count = 1;
        while count < available {
            overrides |= match bytes as u8 {
                0x66 => 1,
                0x67 => 2,
                _ => break,
            };
            bytes >>= 8;
            count += 1;
        }
        let sizes = overrides ^ if self.window_default16 { 3 } else { 0 };
        Ok((bytes & 255) | (sizes << 8) | (count << 16))
    }

    /// Attempt at most `steps` native words, returning on the first trap. With a
    /// zero budget nothing executes. StepLimit preserves the next PC and can be
    /// resumed with another call; it is unrelated to guest x86 timer accounting.
    pub fn run(&mut self, m: &mut Memory, steps: u64) -> Result<Trap, String> {
        for _ in 0..steps {
            if let Some(trap) = self.step(m)? {
                return Ok(trap);
            }
        }
        Ok(self.trap(Cause::StepLimit, 0))
    }
    /// Execute one word: None means completion; Some(trap) means the harness
    /// must handle/stop at that native outcome. Err reports a host/model error,
    /// never an expected x86 guest exception or a request to try another engine.
    pub fn step(&mut self, m: &mut Memory) -> Result<Option<Trap>, String> {
        // Fetch faults precede decode and operand/data access. IALIGN=32 means
        // even a halfword-aligned PC is invalid. Bounds cover all four bytes.
        if self.pc & 3 != 0 {
            return Ok(Some(self.trap(Cause::InstructionMisaligned, self.pc)));
        }
        if self.pc as u64 + 4 > m.ram.len() as u64 {
            return Ok(Some(self.trap(Cause::InstructionAccess, self.pc)));
        }
        // A native store does not update this table. Re-fetch may see an older
        // word until FENCE.I or a colliding fetch evicts it. The PC tag prevents
        // another address in the same slot from supplying the wrong instruction.
        m.observe_fetch(self.pc);
        let slot = (self.pc as usize / 4) % self.fetched.len();
        let word = match self.fetched[slot] {
            Some((pc, w)) if pc == self.pc => w,
            _ => {
                let w = m.read(self.pc, 32);
                self.fetched[slot] = Some((self.pc, w));
                w
            }
        };
        m.observe_operands();
        self.host_steps += 1;
        // RV field positions: opcode[6:0], rd[11:7], funct3[14:12],
        // rs1[19:15], rs2[24:20], funct7[31:25]. d/f/k are rd/funct3/funct7.
        // Capture both source values before a destination write or bank change;
        // rd may alias either source. I-immediates sign-extend from bit 31.
        let mut d = ((word >> 7) & 31) as usize;
        let f = (word >> 12) & 7;
        let a_reg = ((word >> 15) & 31) as usize;
        let a = self.x[a_reg];
        let b_reg = ((word >> 20) & 31) as usize;
        let b = self.x[b_reg];
        let k = word >> 25;
        let imm = ((word as i32) >> 20) as u32;
        // Stage PC and the ordinary destination until all relevant checks pass.
        // Arithmetic/address overflow wraps modulo 2^32 and never traps.
        let mut next = self.pc.wrapping_add(4);
        let mut result = None;
        let illegal = self.trap(Cause::IllegalInstruction, word);
        macro_rules! check {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(t) => return Ok(Some(t)),
                }
            };
        }
        match word & 127 {
            op if op & 3 == 0 && self.bank && word != 0 => {
                let lhs = self.x[8 + (a_reg & 7)];
                let rhs = match b_reg & 15 {
                    n @ 4..=7 => self.x[n + 16],
                    n => self.x[n],
                };
                let (_, flags) = xalu(lhs, rhs, f & 3, 13, self.flags);
                self.flags = flags;
                self.pending_flags = flags;
                if condition(2 + (a_reg >> 3), flags) {
                    let words = (word >> 24) << 6 | (f >> 2) << 5 | ((word >> 2) & 31);
                    let body = self.pc.wrapping_add(sign(words, 14) << 2);
                    next = self.reserve(body.wrapping_sub(4), d as u32);
                }
            }
            op if op & 3 == 1 && self.bank => {
                let kind = (word >> 2) & 7;
                let discard = word & 32 != 0;
                if discard && !matches!(kind, 4 | 5) {
                    return Ok(Some(illegal));
                }
                d = 8 + (d & 7);
                let lane = (word >> 10) & 3;
                let base = self.x[(a_reg & 7) | ((a_reg >> 1) & 8)];
                let addend = if word & (1 << 18) == 0 {
                    sign((word >> 20) << 3 | f, 15)
                } else {
                    let index = self.x[8 + f as usize];
                    (index << ((word >> 20) & 3)).wrapping_add(sign(word >> 22, 10))
                };
                let offset = base.wrapping_add(addend);
                let access = GuestAccess {
                    offset,
                    segment: if word & 64 != 0 { 2 } else { 3 },
                    bytes: [4, 2, 1, 1][lane as usize],
                    store: false,
                    rmw: false,
                    fetch: false,
                    span: true,
                };
                match self.guest_qualify(access) {
                    Err(reason) => next = check!(self.guest_service(word, offset, reason)),
                    Ok(native) => {
                        check!(self.address_range(m, native, access.bytes, false));
                        let rhs = m.read(native, (access.bytes * 8) as u8);
                        if kind == 7 {
                            let shift = if lane == 3 { 8 } else { 0 };
                            let mask = u32::MAX >> (32 - access.bytes * 8);
                            result = Some((self.x[d] & !(mask << shift)) | (rhs << shift));
                        } else {
                            let (value, flags) = xalu(self.x[d], rhs, lane, kind, self.flags);
                            self.pending_flags = flags;
                            self.flags = flags;
                            result = (!discard).then_some(value);
                        }
                    }
                }
            }
            op if op & 3 == 2 && self.bank && a_reg <= 16 => {
                if a_reg == 16 || condition(a_reg, self.flags) {
                    let words = ((word >> 20) << 8) | (f << 5) | ((word >> 2) & 31);
                    let body = self.pc.wrapping_add(sign(words, 20) << 2);
                    next = self.reserve(body.wrapping_sub(4), d as u32 + 1);
                }
            }
            // LUI supplies bits 31:12 and clears the low 12 bits; AUIPC adds
            // that same U-immediate to this instruction's PC, not PC+4.
            0x37 => result = Some(word & 0xfffff000),
            0x17 => result = Some(self.pc.wrapping_add(word & 0xfffff000)),
            // JAL: reconstruct signed J-immediate [20|10:1|11|19:12], with
            // bit 0 implicit zero. Link = PC+4; misaligned target cancels link.
            0x6f => {
                let offset = ((word >> 31) << 20)
                    | (word & 0xff000)
                    | ((word >> 20) & 1) << 11
                    | ((word >> 21) & 1023) << 1;
                next = self.pc.wrapping_add(sign(offset, 21));
                result = Some(self.pc.wrapping_add(4));
            }
            // JALR: signed I-immediate plus the OLD rs1, then clear bit 0.
            // Bit 1 still must be zero: clearing bit 0 does not permit RVC.
            0x67 if f == 0 => {
                next = a.wrapping_add(imm) & !1;
                result = Some(self.pc.wrapping_add(4));
            }
            // BEQ/BNE, BLT/BGE (signed), BLTU/BGEU (unsigned). An untaken
            // branch completes at PC+4 without validating its unused target.
            // B-immediate bit 0 is implicit; bit 12 supplies its sign.
            0x63 => {
                let take = match f {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i32) < (b as i32),
                    5 => (a as i32) >= (b as i32),
                    6 => a < b,
                    7 => a >= b,
                    _ => return Ok(Some(illegal)),
                };
                if take {
                    let offset = ((word >> 31) << 12)
                        | ((word >> 7) & 1) << 11
                        | ((word >> 25) & 63) << 5
                        | ((word >> 8) & 15) << 1;
                    next = self.pc.wrapping_add(sign(offset, 13));
                }
            }
            // LB/LH/LW/LBU/LHU. All use rs1 + signed imm12; LB/LH sign-extend,
            // LBU/LHU zero-extend, LW keeps all bits. Check even when rd=x0.
            0x03 if matches!(f, 0..=2 | 4 | 5) || (f == 6 && !self.one_bank && !self.bank) => {
                let bytes = 1 << (f & 3);
                let addr = a.wrapping_add(imm);
                // The optional platform device is synchronous and word-only.
                // Fetches and guest operations can never trigger this transfer.
                let v = if addr & 0x8000_0003 == 0x8000_0000
                    && bytes == 4
                    && let Some(port) = &mut m.device
                {
                    port.access(addr, None)?
                } else {
                    check!(self.address(m, addr, bytes, false));
                    m.read(addr, (bytes * 8) as u8)
                };
                if f == 6 {
                    if d != 0 {
                        self.inactive[d] = v;
                    }
                } else {
                    result = Some(if f < 2 { sign(v, bytes * 8) } else { v });
                }
            }
            // SB/SH/SW: S-immediate is [31:25|11:7], sign-extended from 12 bits.
            // Write only the low 8/16/32 bits of rs2 in little-endian order,
            // after validating the entire access. Other bytes remain unchanged.
            0x23 if f <= 2 || (f == 6 && !self.one_bank && !self.bank) => {
                let offset = (word >> 25) << 5 | (word >> 7) & 31;
                let addr = a.wrapping_add(sign(offset, 12));
                let bytes = 1 << (f & 3);
                let b = if f == 6 { self.inactive[b_reg] } else { b };
                if addr & 0x8000_0003 == 0x8000_0000
                    && bytes == 4
                    && let Some(port) = &mut m.device
                {
                    port.access(addr, Some(b))?;
                } else {
                    check!(self.address(m, addr, bytes, true));
                    m.write(addr, &b.to_le_bytes()[..bytes as usize])?;
                }
            }
            // ADDI/SLTI/SLTIU/XORI/ORI/ANDI use sign-extended imm12. SLTIU
            // compares unsigned values AFTER that extension (-1 is 0xffffffff).
            // Shifts use five count bits; upper immediate bits must encode the
            // exact SLLI/SRLI/SRAI form. SRAI replicates the input sign bit.
            0x13 => {
                result = Some(match f {
                    0 => a.wrapping_add(imm),
                    2 => u32::from((a as i32) < (imm as i32)),
                    3 => u32::from(a < imm),
                    4 => a ^ imm,
                    6 => a | imm,
                    7 => a & imm,
                    1 if k == 0 => a << (imm & 31),
                    5 if k == 0 => a >> (imm & 31),
                    5 if k == 32 => ((a as i32) >> (imm & 31)) as u32,
                    // RV32 Zbb unary operations have fixed imm12 values.
                    // Zero has 32 leading and trailing zero bits.
                    1 if imm == 0x600 => a.leading_zeros(),
                    1 if imm == 0x601 => a.trailing_zeros(),
                    1 if imm == 0x602 => a.count_ones(),
                    1 if imm == 0x604 => a as i8 as i32 as u32,
                    1 if imm == 0x605 => a as i16 as i32 as u32,
                    5 if imm == 0x287 => u32::from_le_bytes(
                        a.to_le_bytes().map(|byte| if byte == 0 { 0 } else { 255 }),
                    ),
                    5 if imm == 0x698 => a.swap_bytes(),
                    5 if k == 0x30 => a.rotate_right(imm & 31),
                    // RV32 Zbs immediate indices occupy bits 24:20.
                    1 if k == 0x14 => a | (1 << (imm & 31)),
                    1 if k == 0x24 => a & !(1 << (imm & 31)),
                    1 if k == 0x34 => a ^ (1 << (imm & 31)),
                    5 if k == 0x24 => (a >> (imm & 31)) & 1,
                    _ => return Ok(Some(illegal)),
                });
            }
            // Register ALU forms distinguish ADD/SUB and SRL/SRA by funct7.
            // Shift counts are rs2 & 31; SLT/SLTU produce exactly 0 or 1.
            // funct7=1 selects the eight M operations below, with no hidden
            // instruction expansion and no x86 EFLAGS effect.
            0x33 => {
                result = Some(if k == 1 {
                    multiply_divide(f, a, b)
                } else {
                    match (k, f) {
                        (0, 0) => a.wrapping_add(b),
                        (32, 0) => a.wrapping_sub(b),
                        (0, 1) => a << (b & 31),
                        (0, 2) => u32::from((a as i32) < (b as i32)),
                        (0, 3) => u32::from(a < b),
                        (0, 4) => a ^ b,
                        (0, 5) => a >> (b & 31),
                        (32, 5) => ((a as i32) >> (b & 31)) as u32,
                        (0, 6) => a | b,
                        (0, 7) => a & b,
                        // Standard RV32 Zba. Fixed shifts, then wrapping add;
                        // these do not consume/update either x86 status value.
                        (0x10, 2 | 4 | 6) => (a << (f / 2)).wrapping_add(b),
                        // RV32 Zbb: inverted logic, extrema, ZEXT.H and
                        // rotates. Reserved rs2 values of ZEXT.H trap.
                        (32, 4) => !(a ^ b),
                        (32, 6) => a | !b,
                        (32, 7) => a & !b,
                        (5, 4) => (a as i32).min(b as i32) as u32,
                        (5, 5) => a.min(b),
                        (5, 6) => (a as i32).max(b as i32) as u32,
                        (5, 7) => a.max(b),
                        (4, 4) if b_reg == 0 => a & 0xffff,
                        (0x30, 1) => a.rotate_left(b),
                        (0x30, 5) => a.rotate_right(b),
                        // RV32 Zbs register indices wrap modulo 32.
                        (0x14, 1) => a | (1 << (b & 31)),
                        (0x24, 1) => a & !(1 << (b & 31)),
                        (0x34, 1) => a ^ (1 << (b & 31)),
                        (0x24, 5) => (a >> (b & 31)) & 1,
                        _ => return Ok(Some(illegal)),
                    }
                });
            }
            // FENCE: RAM effects already complete in instruction order on this
            // single hart, so no queue remains to drain. Reserved operands are
            // ignored; rd is not written. FENCE alone does not publish code.
            0x0f if f == 0 => (),
            // FENCE.I: preceding stores are complete, discard all fetched words
            // and continue at PC+4. Neither guest source-version checks nor an
            // x86 TLB invalidation is implied by native instruction publication.
            0x0f if f == 1 => {
                self.fetched.fill(None);
                self.fences += 1;
            }
            // Only these exact SYSTEM encodings exist. The faulting PC remains
            // visible, with no link/register write or automatic bank return.
            0x73 if word == 0x00000073 => return Ok(Some(self.trap(Cause::Ecall, 0))),
            0x73 if word == 0x00100073 => return Ok(Some(self.trap(Cause::Breakpoint, 0))),
            // XPROBE.R/W rd,offset,segment. Bank 0 only, funct3 5/6.
            // funct7 = (log2(bytes) << 3) | segment. Widths 1,2,4.
            // Segment 0..5 requires rs2=x0. Encoding 6 uses the old rs2
            // value (0..5). Reject reserved encodings before probing.
            // Like XTLOOK, return a native pointer or -1. Check the
            // software-published segment and data proofs together. A
            // complete unaligned span must fit both segment and page.
            // Firmware owns x86 mode checks in the interpreter and can
            // publish these proofs for any installed XGCTX, including
            // real mode and VM86. XLD/XSW still require protected mode.
            // No memory effect, service, status or fetch-window change.
            // Use the pointer before either proof can expire. Keep write
            // notification and all miss/fault handling in software.
            0x53 if !self.bank && matches!(f, 5 | 6) => {
                let segment = if k & 7 == 6 { b } else { k & 7 };
                if k >> 3 > 2 || segment >= 6 || (k & 7 != 6 && b_reg != 0) {
                    return Ok(Some(illegal));
                }
                let access = GuestAccess {
                    offset: a,
                    segment: segment as usize,
                    bytes: 1 << (k >> 3),
                    store: f == 6,
                    rmw: false,
                    fetch: false,
                    span: true,
                };
                result = Some(self.guest_pointer(access, true).unwrap_or(u32::MAX));
            }
            // XWBASE (funct3 3) installs first and bias, disabling the span.
            // XWLEN (4) sets a byte count in rs1 up to one page and the
            // CS default (rs2 bit 0, one for 16 bits). Count zero clears it.
            // XWADDR (0/1/2) returns rs1+bias if the whole 1/2/4-byte operand
            // fits, or zero otherwise. Both address differences and sums are
            // modulo 2^32. Firmware reserves zero as an invalid pointer.
            // The interpreter publishes a checked ordinary-RAM fetch cursor
            // and expires it along with the software cursor. These words do
            // not check x86 rights or change on guest context updates.
            // Bank 1 cannot access the window and leaves it intact. Reserved
            // fields and oversized counts fault before modifying any state.
            //
            // XWSAVE (funct3 4, funct7 1) sets the same length/default as
            // XWLEN and retains a nonempty span in slot first[15:12].
            // XWBASE disables only the current span. Either length setter
            // with length zero also revokes ALL saved spans. The firmware
            // must do so before any mapping or CS proof can expire.
            // XWRECALL (funct3 0, funct7 1, rs2=x0) indexes by EIP[15:12]
            // from OLD rs1. If that slot covers this byte and the resulting
            // pointer is neither zero nor device space, install its span and
            // default and return the pointer. Otherwise leave the current
            // window untouched and return zero. No instruction bytes are
            // retained, read or prefetched. As usual x0 discards only rd.
            0x53 if !self.bank && f == 0 && k == 1 && b_reg == 0 => {
                let mut pointer = 0;
                if let Some((first, bias, len, default16)) =
                    self.saved_windows[(a >> 12) as usize & 15]
                {
                    let addr = a.wrapping_add(bias);
                    if a.wrapping_sub(first) < len && (1..0x8000_0000).contains(&addr) {
                        self.window = (first, bias, len);
                        self.window_default16 = default16;
                        pointer = addr;
                    }
                }
                result = Some(pointer);
            }
            0x53 if !self.bank && f == 4 && k <= 1 && d == 0 && a <= 4096 => {
                self.window.2 = a;
                self.window_default16 = b & 1 != 0;
                if a == 0 {
                    self.saved_windows.fill(None);
                } else if k == 1 {
                    let (first, bias, len) = self.window;
                    self.saved_windows[(first >> 12) as usize & 15] =
                        Some((first, bias, len, self.window_default16));
                }
            }
            // XWBYTE and XWOP (funct3=7, funct7=0/1, rs2=x0) take an EIP
            // in rs1. Outside the span, at native zero or in device space,
            // return -1 without accessing memory. XWBYTE reads one byte
            // and zero-extends it. XWOP reads up to three current bytes
            // starting at rs1+bias, stopping at the cursor or 32-byte
            // line boundary. Missing RAM in the requested span traps with
            // LoadAccess at the starting native address.
            // XWOP returns opcode | operand16<<8 | address16<<9 | count<<16.
            // Up to two leading 66/67 bytes override the respective defaults
            // by presence, so duplicate prefixes never cancel.
            // Skip only when another byte is available in the span. Count
            // includes the final byte, which can itself be a prefix. No
            // EIP, cursor, flags or memory updates occur.
            0x53 if !self.bank && f == 7 && k <= 1 && b_reg == 0 => {
                result = Some(check!(self.window_bytes(m, a, k == 1)));
            }
            // Experimental XNEXT, one-bank ISS only. Opcode 0x53, funct3=7,
            // bit 31 set, rd=s10, rs1=s4 (start EIP), rs2=s3 (attempts
            // left including the current one). Bits 29:25 are the high bits
            // of the 64 KiB aligned native vector base V (bits 20:16).
            // Bit 30 charges the previous attempt on a backedge, saturating
            // at zero. Clear it at batch entry and on retry after a refill.
            // At zero jump to V+4096 before fetching. On an XWOP miss jump
            // to V+4100 with the current attempt still available. Both exits
            // preserve s1 and s10. A native load fault commits nothing.
            //
            // Otherwise write the XWOP descriptor to s1 and the post-opcode
            // EIP to s10. Jump to V+16*opcode. The target is always aligned.
            // Check access on the next fetch. No cursor, flag or memory
            // changes. Firmware still publishes EIP and handles prefixes.
            // Up to three GPR writes can take multiple clocks on one port.
            #[cfg(feature = "r86chip-iss-xnext")]
            0x53 if self.one_bank && f == 7 && k >= 64 && (d, a_reg, b_reg) == (26, 20, 19) => {
                let base = (k & 31) << 16;
                let backedge = k & 32 != 0;
                let left = b.saturating_sub(u32::from(backedge));
                if left == 0 {
                    next = base + 4096;
                } else {
                    let decoded = check!(self.window_bytes(m, a, true));
                    if decoded == u32::MAX {
                        next = base + 4100;
                    } else {
                        result = Some(a.wrapping_add(decoded >> 16));
                        self.x[9] = decoded;
                        next = base + (decoded & 255) * 16;
                    }
                }
                if backedge {
                    self.x[19] = left;
                }
                self.xnext_stats
                    .get_or_insert_with(Box::default)
                    .observe(backedge, base, next);
            }
            0x53 if !self.bank && k == 0 => match f {
                3 if d == 0 => self.window = (a, b, 0),
                0..=2 if b_reg == 0 => {
                    let (first, bias, len) = self.window;
                    let bytes = 1 << f;
                    result = Some(if len >= bytes && a.wrapping_sub(first) <= len - bytes {
                        a.wrapping_add(bias)
                    } else {
                        0
                    });
                }
                _ => return Ok(Some(illegal)),
            },
            // A partial-register copy shares XALU's lane encoding but does not
            // even replace pending flags. Preserve the OLD rs1 container.
            0x0b if f < 4 && k & 0x40 != 0 => {
                if k & !0x50 != 0 || (k & 0x10 != 0 && f < 2) {
                    return Ok(Some(illegal));
                }
                let mask = [u32::MAX, 0xffff, 0xff, 0xff][f as usize];
                let shift = if f == 3 { 8 } else { 0 };
                let source = (b >> if k & 0x10 != 0 { 8 } else { 0 }) & mask;
                result = Some((a & !(mask << shift)) | (source << shift));
            }
            // Fixed x86 arithmetic/status words. Decode ALL reserved fields
            // before changing pending flags; even rd=x0 performs those checks.
            0x0b if f < 4 => {
                let kind = k & 7;
                if k & !0x3f != 0
                    || (k & 0x10 != 0 && f < 2)
                    || (k & 0x20 != 0 && kind != 0 && kind != 5)
                    || (kind == 7 && ((word >> 20) & 31 != 0 || k & 0x30 != 0))
                {
                    return Ok(Some(illegal));
                }
                let (value, flags) = xalu(a, b, f, k, self.flags);
                result = Some(value);
                self.pending_flags = flags;
                if k & 8 != 0 {
                    self.flags = flags;
                }
            }
            0x0b if f == 7 && k == 1 => {
                result = Some(u32::from(condition((b & 15) as usize, a)));
            }
            0x0b if word >> 20 == 0 => match f {
                4 if d == 0 => {
                    self.flags = a & STATUS_MASK;
                    self.pending_flags = self.flags;
                }
                5 => result = Some((a & !STATUS_MASK) | self.flags),
                6 => {
                    // One RF write plus a separate status write, with no third
                    // operand or extra general-register write port.
                    result = Some(a);
                    self.flags = self.pending_flags;
                }
                7 if a_reg < 16 => result = Some(u32::from(condition(a_reg, self.flags))),
                _ => return Ok(Some(illegal)),
            },
            // Translation-only assist. All miss causes are ordinary results:
            // the runtime branches to software while old guest state is intact.
            // Indexing the table cannot touch guest RAM or perform MMIO.
            0x2b => {
                let index = (a >> 12) as usize & (self.guest_dtlb.len() - 1);
                match f {
                    0 if word >> 24 == 0 && (word >> 20) & 3 != 3 => {
                        let mode = word >> 20;
                        let align_mask = (1 << (mode & 3)) - 1;
                        let required = [1, 2, 4, 3][(mode >> 2) as usize];
                        let entry = self.guest_mapping(a, mode >> 2 == 2, align_mask + 1);
                        if let Some(stats) = &mut self.tlb_stats {
                            stats.probe(
                                false,
                                (mode >> 2) as usize,
                                entry,
                                a,
                                if a & align_mask != 0 { 3 } else { 0 },
                            );
                        }
                        result = Some(match entry {
                            Some(entry)
                                if entry.linear_page == a & !0xfff
                                    && entry.rights & required == required
                                    && a & align_mask == 0 =>
                            {
                                // The fill's window check excludes the sentinel
                                // and proves this addition cannot wrap.
                                entry.native_page | (a & 0xfff)
                            }
                            _ => u32::MAX,
                        });
                    }
                    1 if d == 0
                        && match k {
                            0 => b & 0xffc == 0 || b & 0xfff == 9,
                            1 => b & 0xffb == 0,
                            _ => false,
                        } =>
                    {
                        let page = b & !0xfff;
                        let cpl = self.guest_cpl();
                        let table: &mut [_] = if k == 0 {
                            &mut self.guest_dtlb[..]
                        } else {
                            &mut self.guest_itlb
                        };
                        let slot = (a >> 12) as usize & (table.len() - 1);
                        // The aperture is checked once at publication, not on
                        // every hit. Aligned exclusive bounds prove the entire
                        // page is in range. Rejecting a refill evicts the OLD
                        // mapping too, so a stale successful pointer cannot win.
                        let mapping = (page >= self.guest_region.0 && page < self.guest_region.1)
                            .then_some(GuestMapping {
                                linear_page: a & !0xfff,
                                native_page: page,
                                rights: b & 7,
                                cpl,
                            });
                        if let Some(stats) = &mut self.tlb_stats {
                            stats.fill(table[slot], mapping, b & 7);
                        }
                        if k == 0 {
                            self.guest_write_line =
                                (mapping.is_some() && b & 8 != 0).then_some(a >> 6);
                        }
                        table[slot] = mapping;
                    }
                    2 if d == 0 && word >> 20 == 0 => {
                        if let Some(stats) = &mut self.tlb_stats {
                            stats.invalidate(
                                0,
                                usize::from(self.guest_dtlb[index].is_some())
                                    + usize::from(
                                        self.guest_itlb[index & (FETCH_ROWS - 1)].is_some(),
                                    ),
                            );
                        }
                        self.guest_dtlb[index] = None;
                        self.guest_write_line = None;
                        self.guest_itlb[index & (FETCH_ROWS - 1)] = None;
                    }
                    3 if d == 0 && a_reg == 0 && word >> 20 == 0 => {
                        self.invalidate_guest_mappings(1, false);
                    }
                    4 if d == 0 && k == 0 && (a | b) & 0xfff == 0 && a <= b => {
                        self.guest_region = (a, b);
                        self.invalidate_guest_mappings(2, false);
                    }
                    5 if d == 0 && k == 0 && a & !0x3f == 0 => {
                        if self.guest_context != Some((a, b)) {
                            let cpl_only = self.guest_context.is_some_and(|(control, identity)| {
                                identity == b && a & 9 == 1 && (control ^ a) & 15 == 0
                            });
                            self.invalidate_guest_mappings(3, cpl_only);
                            self.return_stack.clear();
                            self.guest_segments.fill(GuestSegment::default());
                        }
                        self.guest_context = Some((a, b));
                    }
                    6 if d < 6 && (k < 8 || d != 1 && matches!(k, 9 | 11)) => {
                        self.guest_segments[d] = GuestSegment {
                            base: a,
                            limit: b,
                            rights: k,
                        };
                    }
                    7 if d == 0 && word >> 20 == 0 && a & 3 == 0 => {
                        self.guest_service_vector = a;
                    }
                    7 if (word >> 20) & 31 == 0 && k == 1 && a_reg < 8 => {
                        result = Some(match a_reg {
                            0..=3 => self.guest_service[a_reg],
                            4 => self.guest_context.unwrap_or_default().0,
                            5 => self.guest_context.unwrap_or_default().1,
                            6 => self.guest_service_vector,
                            _ => u32::from(self.guest_service_active),
                        });
                    }
                    7 if d == 0
                        && (word >> 20) & 31 == 0
                        && k == 2
                        && self.guest_service_active =>
                    {
                        next = if a_reg == 0 { self.guest_service[0] } else { a };
                        if next & 3 != 0 {
                            return Ok(Some(self.trap(Cause::InstructionMisaligned, next)));
                        }
                        self.guest_service_active = false;
                    }
                    _ => return Ok(Some(illegal)),
                }
            }
            0x5b => {
                let store = f & 4 != 0;
                let register_segment = k & 64 != 0;
                let segment = if register_segment { b } else { k & 7 };
                let rmw = k & 8 != 0;
                let fetch = k & 16 != 0;
                let extra = k & 32 != 0;
                let unaligned_fetch = fetch && extra;
                if f & 3 == 3
                    || segment >= 6
                    || (register_segment && k & 7 != 0)
                    || (store && (d != 0 || rmw || fetch || register_segment))
                    || (!store
                        && ((!register_segment && (word >> 20) & 31 != 0) || (extra && !fetch)))
                    || (fetch && (segment != 1 || rmw))
                {
                    return Ok(Some(illegal));
                }
                let access = GuestAccess {
                    offset: a,
                    segment: segment as usize,
                    bytes: 1 << (f & 3),
                    store,
                    rmw,
                    fetch,
                    span: unaligned_fetch,
                };
                match self.guest_qualify(access) {
                    Err(reason) => next = check!(self.guest_service(word, a, reason)),
                    Ok(native) => {
                        check!(self.address_range(m, native, access.bytes, store));
                        if store {
                            m.write(native, &b.to_le_bytes()[..access.bytes as usize])?;
                            if extra {
                                self.flags = self.pending_flags;
                            }
                        } else {
                            result = Some(m.read(native, (access.bytes * 8) as u8));
                        }
                    }
                }
            }
            // XLDD: guest load at rs1+imm through DS (0x07) or SS (0x47).
            0x07 | 0x47 => {
                let offset = a.wrapping_add(imm);
                let access = GuestAccess {
                    offset,
                    segment: if word & 0x40 != 0 { 2 } else { 3 },
                    bytes: [1, 2, 4, 4, 1, 2, 1, 2][f as usize],
                    store: false,
                    rmw: matches!(f, 3 | 6 | 7),
                    fetch: false,
                    span: true,
                };
                match self.guest_qualify(access) {
                    Err(reason) => next = check!(self.guest_service(word, offset, reason)),
                    Ok(native) => {
                        check!(self.address_range(m, native, access.bytes, false));
                        let v = m.read(native, (access.bytes * 8) as u8);
                        result = Some(if f < 2 { sign(v, access.bytes * 8) } else { v });
                    }
                }
            }
            // XPUSHRET: PUSH of a return EIP that also records its native block.
            0x77 if f == 7 && !self.one_bank => {
                let offset = a.wrapping_sub(4);
                let access = GuestAccess {
                    offset,
                    segment: 2,
                    bytes: 4,
                    store: true,
                    rmw: false,
                    fetch: false,
                    span: true,
                };
                match self.guest_qualify(access) {
                    Err(reason) => next = check!(self.guest_service(word, offset, reason)),
                    Ok(native) => {
                        check!(self.address_range(m, native, 4, true));
                        m.write(native, &b.to_le_bytes())?;
                        if a_reg != 0 {
                            self.x[a_reg] = offset;
                        }
                        let words = sign((word >> 25) << 5 | (word >> 7) & 31, 12);
                        if self.return_stack.len() == 8 {
                            self.return_stack.remove(0);
                        }
                        self.return_stack
                            .push((b, self.pc.wrapping_add(words << 2)));
                    }
                }
            }
            // XSWD: guest store at rs1+imm through DS (0x27) or SS (0x77).
            // funct3 bit 2 writes the offset back to rs1 after the store.
            0x27 | 0x77 if f & 3 != 3 => {
                let offset = a.wrapping_add(sign((word >> 25) << 5 | (word >> 7) & 31, 12));
                let access = GuestAccess {
                    offset,
                    segment: if word & 0x40 != 0 { 2 } else { 3 },
                    bytes: 1 << (f & 3),
                    store: true,
                    rmw: false,
                    fetch: false,
                    span: true,
                };
                match self.guest_qualify(access) {
                    Err(reason) => next = check!(self.guest_service(word, offset, reason)),
                    Ok(native) => {
                        check!(self.address_range(m, native, access.bytes, true));
                        m.write(native, &b.to_le_bytes()[..access.bytes as usize])?;
                        if f & 4 != 0 && a_reg != 0 {
                            self.x[a_reg] = offset;
                        }
                    }
                }
            }
            // XALUI and XINC/XDEC: dword XALU.C with an immediate operand.
            0x1b => {
                let (control, rhs) = match f {
                    7 if imm == 1 => (0x28, 1),
                    7 if imm == u32::MAX => (0x2d, 1),
                    7 => return Ok(Some(illegal)),
                    _ => (8 | f, imm),
                };
                let (value, flags) = xalu(a, rhs, 0, control, self.flags);
                result = Some(value);
                self.pending_flags = flags;
                self.flags = flags;
            }
            // XSH selects the same lane for input, writeback and status.
            0x3b if k < 8 && (f < 5 || (f < 7 && k & 1 != 0 && b_reg == 1)) => {
                let count = if k & 1 != 0 { b_reg as u32 } else { b & 31 };
                result = Some(a);
                if count != 0 {
                    let (value, flags) = xshift(a, count, f, k >> 1, self.flags);
                    result = Some(value);
                    self.pending_flags = flags;
                    self.flags = flags;
                }
            }
            0x3b if f == 7 && k & 1 == 0 && self.bank => {
                let count = if k < 4 { self.x[9] & 31 } else { k >> 2 };
                result = Some(a);
                if count != 0 {
                    let (value, carry) = if k & 2 == 0 {
                        (a << count | b >> (32 - count), (a >> (32 - count)) & 1)
                    } else {
                        (a >> count | b << (32 - count), (a >> (count - 1)) & 1)
                    };
                    let overflow = if count == 1 {
                        (a ^ value) >> 20
                    } else {
                        self.flags
                    };
                    self.flags = result_status(value, 1 << 31)
                        | carry
                        | (self.flags & 0x10)
                        | (overflow & 0x800);
                    self.pending_flags = self.flags;
                    result = Some(value);
                }
            }
            // Jump table and guest budget.
            0x6b if !self.one_bank => {
                let row = a as usize & (JUMP_ROWS - 1);
                let page = (a >> 12 & 31) as usize;
                match f {
                    0 if d == 0 && word >> 21 == 0 => {
                        let popped = if word >> 20 == 1 {
                            self.return_stack.pop()
                        } else {
                            None
                        };
                        if let Some((_, native)) = popped.filter(|e| e.0 == a) {
                            next = native;
                        } else if let Some((eip, native, cpl, generation)) = self.jump_table[row]
                            && eip == a
                            && cpl == self.guest_cpl()
                            && generation == self.jump_pages[page]
                        {
                            next = native;
                        }
                    }
                    1 if d == 0 && k == 0 && b & 3 == 0 => {
                        self.jump_table[row] =
                            Some((a, b, self.guest_cpl(), self.jump_pages[page]));
                    }
                    2 if d == 0 && word >> 20 == 0 => {
                        self.jump_table[row] = None;
                        self.return_stack.clear();
                    }
                    2 if d == 0 && word >> 20 == 1 => {
                        self.jump_pages[page] = self.jump_pages[page].wrapping_add(1);
                        if self.jump_pages[page] == 0 {
                            self.jump_table.fill(None);
                            self.jump_pages.fill(0);
                        }
                        self.return_stack.clear();
                    }
                    3 if d == 0 && a_reg == 0 && word >> 20 == 0 => {
                        self.jump_table.fill(None);
                        self.jump_pages.fill(0);
                        self.return_stack.clear();
                    }
                    4 if self.bank && d == 0 && a_reg == 0 => {
                        next = self.reserve(self.pc, word >> 20);
                    }
                    5 if d == 0 && word >> 20 == 0 => self.tick = a,
                    6 if a_reg == 0 && word >> 20 == 0 => result = Some(self.tick),
                    _ => return Ok(Some(illegal)),
                }
            }
            // Private context words, using ordinary RV operand positions. Each
            // guard is part of the encoding: a disallowed bank or nonzero
            // reserved field traps instead of partially performing the operation.
            0x7b => match f {
                0 if (k == 0 || (!self.bank && matches!(k, 2 | 3))) && a <= 255 && a >> 6 != 3 => {
                    // Code qualification failure is a try-result, not a native
                    // service redirect. The same Rust decoder continues once.
                    match self.effective_address(m, a, b, k) {
                        Ok(Some((offset, info))) => {
                            result = Some(offset);
                            self.ea_info = info;
                        }
                        Ok(None) => self.ea_info = u32::MAX,
                        Err(trap) => return Ok(Some(trap)),
                    }
                }
                1 if a_reg == 0 && word >> 20 == 0 => result = Some(self.ea_info),
                2 if d == 0 && word >> 20 == 0 && a & 3 == 0 && a <= 0xffff_ffe0 => {
                    self.ea_regs = Some(a);
                    self.ea_info = u32::MAX;
                }
                3 if a_reg < 16 && (word >> 20) & 31 == 0 => {
                    if condition(a_reg, self.flags) {
                        let offset = ((word >> 31) << 12)
                            | ((word >> 7) & 1) << 11
                            | ((word >> 25) & 63) << 5
                            | ((word >> 8) & 15) << 1;
                        next = self.pc.wrapping_add(sign(offset, 13));
                    }
                }
                _ if self.one_bank => return Ok(Some(illegal)),
                // XENTER rs1: funct3=4, rd=0, imm12=0, bank 0 only.
                // Validate target alignment before parking the runtime bank.
                // Save PC+4, select bank 1, then fetch rs1's OLD bank-0 value.
                // An aligned out-of-RAM target faults on the NEXT fetch, after
                // entry; bank 1 is not an automatic sandbox or x86 checkpoint.
                4 if !self.bank && d == 0 && word >> 20 == 0 => {
                    if a & 3 != 0 {
                        return Ok(Some(self.trap(Cause::InstructionMisaligned, a)));
                    }
                    self.return_pc = next;
                    self.bank = true;
                    self.bank_enters += 1;
                    core::mem::swap(&mut self.x, &mut self.inactive);
                    next = a;
                }
                // XLEAVE reason: funct3=5, rd=rs1=0, bank 1 only. Bits 31:20
                // are an unsigned reason, not a sign-extended address. Record
                // bank-1 PC+4 for inspection and return to the saved runtime PC.
                // This is not guest x86 EIP and does not validate a continuation.
                5 if self.bank && d == 0 && a_reg == 0 => {
                    self.pending_flags = self.flags;
                    self.bank_reason = word >> 20;
                    self.bank_pc = next;
                    self.bank = false;
                    core::mem::swap(&mut self.x, &mut self.inactive);
                    next = self.return_pc;
                }
                // Bank 0 only, funct3=6, rs2=0:
                //   funct7=0: XREAD rd, bank1_reg; rs1 is a register INDEX.
                //   funct7=1: XINFO rd, selector; rs1 is a selector, not x[rs1].
                // rd names the active bank's destination, with usual x0 discard.
                // XREAD can read parked x0; XINFO validates even if rd is zero.
                6 if !self.bank && (word >> 20) & 31 == 0 && k <= 1 => {
                    result = Some(if k == 0 {
                        self.inactive[a_reg]
                    } else {
                        // 0: last leave reason; 1: last leave's PC+4;
                        // 2: current experimental ISA identity. Other selectors
                        // are illegal. This ID is not a compatibility promise.
                        match a_reg {
                            0 => self.bank_reason,
                            1 => self.bank_pc,
                            2 => 0x4232_0007,
                            _ => return Ok(Some(illegal)),
                        }
                    });
                }
                // XWRITE bank1_reg, rs1: funct3=7, imm12=0, bank 0 only.
                // rd names the PARKED destination; rs1 supplies an ACTIVE value.
                // Preserve parked x0, leave active GPRs untouched, then PC += 4.
                7 if !self.bank && word >> 20 == 0 => {
                    if d != 0 {
                        self.inactive[d] = a;
                    }
                }
                _ => return Ok(Some(illegal)),
            },
            _ => return Ok(Some(illegal)),
        }
        // A taken branch/jump checks target alignment before publishing rd/PC.
        // Target ACCESS is checked by the next fetch, so an aligned out-of-RAM
        // JAL/JALR target preserves the completed link write. Sequential PC+4
        // and saved bank continuations are aligned by the execution invariants.
        if next & 3 != 0 {
            return Ok(Some(self.trap(Cause::InstructionMisaligned, next)));
        }
        // x0 suppresses only destination writeback, never instruction checks or
        // memory effects. All operands were read before this point (rd==rs1/rs2).
        if let Some(value) = result {
            if d != 0 {
                self.x[d] = value;
            }
        }
        self.pc = next;
        match (word & 0x7f, f) {
            (0x0b, 0..=3) if k & 0x40 == 0 => self.xalu_ops += 1,
            (0x2b, 0) => {
                self.tlb_lookups += 1;
                self.tlb_hits += u64::from(result != Some(u32::MAX));
            }
            (0x2b, 1) => self.tlb_fills += 1,
            (0x5b, 0..=2) => {
                self.xld_ops += 1;
                self.xld_hits += u64::from(result.is_some());
            }
            (0x7b, 0) => {
                self.xea_ops += 1;
                self.xea_hits += u64::from(result.is_some());
            }
            _ => (),
        }
        self.retired_steps += 1;
        Ok(None)
    }
}

/// XALU after encoding validation. The widened arithmetic below expresses
/// mathematical carry/borrow, rather than prescribing a 64-bit hardware adder.
/// RTL needs a width-selected result and carry from a 33-bit add/subtract path.
/// Tests compare independent integer mathematics and the shared interpreter;
/// v86 arith.rs agrees on arithmetic flags, INC/DEC CF and cleared logic AF.
fn xalu(a: u32, b: u32, lane: u32, control: u32, incoming: u32) -> (u32, u32) {
    let bits = match lane {
        0 => 32,
        1 => 16,
        _ => 8,
    };
    let shift = if lane == 3 { 8 } else { 0 };
    let mask = u32::MAX >> (32 - bits);
    let selected = (a >> shift) & mask;
    let kind = control & 7;
    let (lhs, rhs) = if kind == 7 {
        (0, selected)
    } else {
        (
            selected,
            (b >> if control & 0x10 != 0 { 8 } else { 0 }) & mask,
        )
    };
    let carry = if kind == 2 || kind == 3 {
        incoming & 1
    } else {
        0
    };
    let subtract = matches!(kind, 3 | 5 | 7);
    let logic = matches!(kind, 1 | 4 | 6);
    let result = match kind {
        1 => lhs | rhs,
        4 => lhs & rhs,
        6 => lhs ^ rhs,
        _ if subtract => lhs.wrapping_sub(rhs).wrapping_sub(carry),
        _ => lhs.wrapping_add(rhs).wrapping_add(carry),
    } & mask;
    let sign = 1 << (bits - 1);
    let mut flags = result_status(result, sign);
    if !logic {
        let cf = if subtract {
            (lhs as u64) < rhs as u64 + carry as u64
        } else {
            lhs as u64 + rhs as u64 + carry as u64 > mask as u64
        };
        let of = (lhs ^ result) & (if subtract { lhs ^ rhs } else { !(lhs ^ rhs) }) & sign != 0;
        flags |= u32::from(cf) | ((lhs ^ rhs ^ result) & 0x10) | u32::from(of) << 11;
    }
    if control & 0x20 != 0 {
        flags = (flags & !1) | (incoming & 1);
    }
    ((a & !(mask << shift)) | (result << shift), flags)
}

fn result_status(result: u32, sign: u32) -> u32 {
    u32::from((result as u8).count_ones().is_multiple_of(2)) << 2
        | u32::from(result == 0) << 6
        | u32::from(result & sign != 0) << 7
}

/// XSH for a nonzero count below 32. RCL and RCR take only count one.
fn xshift(a: u32, count: u32, kind: u32, lane: u32, incoming: u32) -> (u32, u32) {
    let width = [32, 16, 8, 8][lane as usize];
    let shift = if lane == 3 { 8 } else { 0 };
    let mask = u32::MAX >> (32 - width);
    let src = (a >> shift) & mask;
    let signed = sign(src, width);
    let turn = count & (width - 1);
    let result = match kind {
        0 => src << count,
        1 => src >> count,
        2 => ((signed as i32) >> count) as u32,
        3 => (src << turn) | (src >> (width - turn)),
        4 => (src >> turn) | (src << (width - turn)),
        5 => (src << 1) | (incoming & 1),
        _ => (src >> 1) | ((incoming & 1) << (width - 1)),
    } & mask;
    let top = result >> (width - 1);
    let (cf, of) = match kind {
        0 => {
            let last = ((src << (count - 1)) >> (width - 1)) & 1;
            (last, last ^ top)
        }
        1 => (
            (src >> (count - 1)) & 1,
            u32::from(count == 1) & (signed >> 31),
        ),
        2 => ((signed >> (count - 1)) & 1, 0),
        3 => (result & 1, top ^ (result & 1)),
        4 => (top, top ^ ((result >> (width - 2)) & 1)),
        5 => (src >> (width - 1), top ^ (src >> (width - 1))),
        _ => (src & 1, top ^ ((result >> (width - 2)) & 1)),
    };
    let flags = if kind >= 3 {
        incoming & 0xd4
    } else {
        result_status(result, 1 << (width - 1))
    };
    (
        (a & !(mask << shift)) | (result << shift),
        flags | cf | of << 11,
    )
}

/// The x86 condition numbering pairs each predicate with its negation. AF has
/// no condition code. Only committed status is observable by this operation.
fn condition(cc: usize, flags: u32) -> bool {
    let cf = flags & 1 != 0;
    let pf = flags & 4 != 0;
    let zf = flags & 0x40 != 0;
    let sf = flags & 0x80 != 0;
    let of = flags & 0x800 != 0;
    [of, cf, zf, cf || zf, sf, pf, sf != of, zf || sf != of][cc >> 1] ^ (cc & 1 != 0)
}

/// Sign-extend the low `bits` into the RV32 bit pattern; widths are decoded
/// constants in 1..=32, not unchecked external operands.
fn sign(value: u32, bits: u32) -> u32 {
    ((value << (32 - bits)) as i32 >> (32 - bits)) as u32
}
/// RV32M funct3 order: MUL, MULH, MULHSU, MULHU, DIV, DIVU, REM, REMU.
/// MUL returns low 32 bits; high-half forms use signed/signed, signed/unsigned
/// and unsigned/unsigned 64-bit products respectively. MULHSU widens unsigned b
/// to a nonnegative i64, preserving values above i32::MAX.
///
/// Division by zero returns all ones for the quotient and the original dividend
/// for the remainder, without a trap. Signed division truncates toward zero;
/// nonzero remainder has the dividend's sign. MIN/-1 returns MIN and remainder
/// zero; wrapping_div/rem express this ISA result without a host overflow panic.
/// Each call completes one native word here; iterative hardware latency is
/// deliberately outside this functional model.
fn multiply_divide(f: u32, a: u32, b: u32) -> u32 {
    match f {
        0 => a.wrapping_mul(b),
        1 => (((a as i32 as i64) * (b as i32 as i64)) >> 32) as u32,
        2 => (((a as i32 as i64) * (b as i64)) >> 32) as u32,
        3 => ((a as u64 * b as u64) >> 32) as u32,
        4 if b == 0 => u32::MAX,
        4 => (a as i32).wrapping_div(b as i32) as u32,
        5 => a.checked_div(b).unwrap_or(u32::MAX),
        6 if b == 0 => a,
        6 => (a as i32).wrapping_rem(b as i32) as u32,
        7 => a.checked_rem(b).unwrap_or(a),
        _ => unreachable!(),
    }
}

/// Load a static little-endian RV32 executable into stopped physical RAM.
///
/// Host setup only: no guest instruction, native loader service or automatic
/// x86 translation happens here. Validate the complete program-header layout,
/// all load ranges and entry point before copying bytes, so a malformed image
/// cannot leave a partially loaded program. Copy file bytes and zero each
/// segment's BSS; the firmware entry stub initializes stack and ABI registers.
/// ELF permission flags qualify the entry point, not runtime RAM permissions.
pub fn load_elf(bytes: &[u8], m: &mut Memory) -> Result<u32, String> {
    let u16at = |n| -> Result<u16, String> {
        Ok(u16::from_le_bytes(
            bytes
                .get(n..n + 2)
                .ok_or("truncated ELF")?
                .try_into()
                .unwrap(),
        ))
    };
    let u32at = |n| -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            bytes
                .get(n..n + 4)
                .ok_or("truncated ELF")?
                .try_into()
                .unwrap(),
        ))
    };
    // ELF32, little endian, current format, ET_EXEC, EM_RISCV, e_flags=0:
    // this accepts the plain integer ABI and rejects compressed/embedded/float
    // ABI flags. No relocations or dynamic linking are performed by the harness.
    if bytes.get(..7) != Some(b"\x7fELF\x01\x01\x01")
        || u16at(16)? != 2
        || u16at(18)? != 243
        || u32at(20)? != 1
        || u32at(36)? != 0
        || u16at(40)? != 52
        || u16at(42)? != 32
    {
        return Err("expected static RV32IM soft-float ELF32 (no RVC/RVE)".into());
    }
    let entry = u32at(24)?;
    let start = u32at(28)? as usize;
    let count = u16at(44)? as usize;
    if count == 0
        || start
            .checked_add(count * 32)
            .is_none_or(|end| end > bytes.len())
    {
        return Err("invalid ELF program header table".into());
    }
    // Collect validated PT_LOAD segments without modifying RAM. Virtual and
    // physical addresses must match because this core has no native MMU.
    let mut segments = Vec::new();
    let mut executable_entry = false;
    for n in 0..count {
        let h = start + n * 32;
        // Reject PT_DYNAMIC/PT_INTERP; non-load metadata is otherwise ignored.
        match u32at(h)? {
            2 | 3 => return Err("dynamic ELF is unsupported".into()),
            1 => (),
            _ => continue,
        }
        let offset = u32at(h + 4)? as usize;
        let addr = u32at(h + 8)?;
        let filesz = u32at(h + 16)? as usize;
        let size = u32at(h + 20)? as usize;
        if addr != u32at(h + 12)?
            || filesz > size
            || addr as u64 + size as u64 > m.ram.len() as u64
            || offset
                .checked_add(filesz)
                .is_none_or(|end| end > bytes.len())
        {
            return Err("ELF segment outside file/RAM or nonidentity address".into());
        }
        let end = addr as usize + size;
        if segments
            .iter()
            .any(|&(a, s, _, _)| (addr as usize) < a + s && a < end)
        {
            return Err("overlapping ELF segments".into());
        }
        // At least a whole aligned instruction at e_entry must fit in a segment
        // marked executable. The remaining RAM is still ordinary physical RAM.
        executable_entry |=
            u32at(h + 24)? & 1 != 0 && entry >= addr && entry as u64 + 4 <= end as u64;
        segments.push((addr as usize, size, offset, filesz));
    }
    if entry & 3 != 0 || !executable_entry {
        return Err("ELF entry outside aligned executable RAM".into());
    }
    for (addr, size, offset, filesz) in segments {
        m.write(addr as u32, &bytes[offset..offset + filesz])?;
        m.write((addr + filesz) as u32, &vec![0; size - filesz])?;
    }
    Ok(entry)
}
