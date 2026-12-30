package r86chip

import chisel3._
import chisel3.util._

// Pipeline-facing ports of the caches. A read is two-phase: an address is
// presented in one clock and answered (hit, word, error) in the next. Nothing
// here stalls the pipeline: a miss is only reported, and the core replays the
// instruction after the line has been filled.
class CacheIO(d: CacheShape) extends Bundle {
  // Instruction side. i_check says the answer is wanted; a wanted miss
  // requests its line by itself.
  val i_addr = Input(UInt(32.W))
  val i_check = Input(Bool())
  val i_cancel = Input(Bool())
  val i_hit = Output(Bool())
  val i_word = Output(UInt(32.W))
  val i_error = Output(Bool())
  // Data side. d_fill requests a line. d_take consumes a hit or error.
  val d_addr = Input(UInt(32.W))
  val d_separate = Input(Bool())
  val d_hit = Output(Bool())
  val d_way = Output(UInt(d.wayBits.W))
  val d_word = Output(UInt(32.W))
  val d_words = Output(Vec(d.ways, UInt(32.W)))
  val d_words_valid = Output(Bool())
  val d_hits = Output(UInt(d.ways.W))
  val d_error = Output(Bool())
  val d_take = Input(Bool())
  val d_fill = Input(Bool())
  val d_fill_line = Input(UInt(27.W))
  // Native word address of a committed store into a resident data line.
  val s_valid = Input(Bool())
  val s_word = Input(UInt(30.W))
  val s_way = Input(UInt(d.wayBits.W))
  val s_data = Input(UInt(32.W))
  val s_strb = Input(UInt(4.W))
  // The core is quiet when no store can commit; busy asks it to become so.
  val quiet = Input(Bool())
  val busy = Output(Bool())
  val ram = new RamPort
  // A rising edge on sync writes every changed line back; synced pulses after.
  val sync = Input(Bool())
  val synced = Output(Bool())
}

// One RamPort serves the instruction and data caches. Both use
// 32-byte lines with tags and data in block RAM. The data cache is
// write-back, with one RAM per byte lane so a store needs no read, and one
// "changed" bit per line in its own RAM, set at commit. The instruction cache
// snoops committed writes and can fill directly from the data RAM.
//
// The sequencer starts a job only when the core is quiet, so no store can
// commit into a line that is being written back or replaced. No hit is
// reported while it runs.
class Cache(iSetBits: Int, dSetBits: Int, iWays: Int, dWays: Int) extends Module {
  val iShape = CacheShape(iSetBits, iWays)
  val dShape = CacheShape(dSetBits, dWays)
  val io = IO(new CacheIO(dShape))
  val ic = Module(new CacheStore(iShape, 1))
  val dc = Module(new CacheStore(dShape, 4))
  val seq = Module(new CacheSequencer(iShape, dShape))
  val changed = Seq.fill(dShape.ways)(Module(new BlockRam(dSetBits, 1)))
  val wantI = RegInit(false.B)
  val wantD = RegInit(false.B)
  val iLine = Reg(UInt(27.W))
  val dLine = Reg(UInt(27.W))
  val syncSeen = RegInit(false.B)
  // A failed fill is reported to the next access of that line.
  val errValid = RegInit(false.B)
  val errI = Reg(Bool())
  val errLine = Reg(UInt(27.W))

  val ready = !seq.io.active && !ic.io.sweeping && !dc.io.sweeping
  val start = ready && io.quiet && !io.s_valid
  seq.io.want_d := start && wantD
  seq.io.want_i := start && wantI && !io.i_cancel
  seq.io.want_sync := start && io.sync && !syncSeen
  seq.io.i_line := iLine
  seq.io.d_line := dLine
  seq.io.i_hit := ic.io.hit
  seq.io.d_hit := dc.io.hit
  seq.io.d_way := dc.io.way
  seq.io.d_row := dc.io.row
  seq.io.d_words := dc.io.words
  seq.io.changed_data := VecInit(changed.map(_.io.read_data(0))).asUInt
  io.ram <> seq.io.ram
  io.synced := seq.io.synced
  io.busy := !ready || wantD || wantI || (io.sync && !syncSeen)

  // Fold low tag bits into the instruction set index. Keep four
  // consecutive lines together in the three-way cache, pairs elsewhere.
  // Read, fill and store snoop use the same key and retain the full tag.
  private val runBits = if (iWays == 3) 2 else 1
  def iKey(line: UInt): UInt =
    line ^ (line(math.min(25, 2 * iSetBits - 1 - runBits), iSetBits) << runBits)
  val readI = Mux(seq.io.steer, seq.io.read_addr, io.i_addr)
  ic.io.read_addr := Cat(iKey(readI(31, 5)), readI(4, 0))
  ic.io.concurrent_words := false.B
  ic.io.snoop := io.s_valid
  ic.io.snoop_line := iKey(io.s_word(29, 3))
  ic.io.row_write := seq.io.i_row_write
  ic.io.row_index := iKey(seq.io.line)(iSetBits - 1, 0)
  ic.io.row_value := seq.io.i_row_value
  ic.io.word_enable := seq.io.word_write_i
  ic.io.word_way := seq.io.word_way(iShape.wayBits - 1, 0)
  // Keep the wide I RAM write address off the burst request address nets.
  // The accepted line stays in iLine for the entire fill or D transfer.
  ic.io.word_slot := Cat(iKey(iLine)(iSetBits - 1, 0), seq.io.word_beat)
  ic.io.word_data := seq.io.i_word_data

  dc.io.read_addr := Mux(seq.io.steer, seq.io.read_addr, io.d_addr)
  dc.io.concurrent_words := !seq.io.active && io.d_separate
  dc.io.snoop := false.B
  dc.io.snoop_line := 0.U
  dc.io.row_write := seq.io.d_row_write
  dc.io.row_index := seq.io.line(dSetBits - 1, 0)
  dc.io.row_value := seq.io.d_row_value
  dc.io.word_enable := Mux(seq.io.word_write_d, 15.U, Mux(io.s_valid, io.s_strb, 0.U))
  // A transfer starts with the store port drained and owns it until
  // settle. Only the write strobe needs to wait for a response beat.
  dc.io.word_way := Mux(seq.io.active, seq.io.word_way(dShape.wayBits - 1, 0), io.s_way)
  dc.io.word_slot := Mux(seq.io.active,
    Cat(seq.io.line(dSetBits - 1, 0), seq.io.word_beat), io.s_word(dShape.slotBits - 1, 0))
  dc.io.word_data := Mux(seq.io.active, io.ram.rsp.bits.data, io.s_data)

  // Read all dirty bits with the tags. A store or a completed transfer
  // changes one bit without reading the other ways.
  for ((ram, way) <- changed.zipWithIndex) {
    ram.io.clk := clock
    ram.io.read_addr := seq.io.line(dSetBits - 1, 0)
    ram.io.write_enable := (seq.io.changed_write && seq.io.changed_way === way.U) ||
      (io.s_valid && io.s_way === way.U)
    ram.read_enable := !ram.io.write_enable
    ram.io.write_addr := Mux(seq.io.changed_write, seq.io.line(dSetBits - 1, 0),
      io.s_word(dSetBits + 2, 3))
    ram.io.write_data := !seq.io.changed_write
  }

  val iAddr = RegNext(readI)
  val dAddr = dc.io.addr
  val iErr = iAddr(31) || (errValid && errI && errLine === iAddr(31, 5))
  val dErr = errValid && !errI && errLine === dAddr(31, 5)
  io.i_hit := ready && !iAddr(31) && ic.io.hit && !iErr
  io.i_word := ic.io.word
  io.i_error := ready && iErr
  io.d_hit := ready && !dAddr(31) && dc.io.hit && !dErr
  io.d_way := dc.io.way
  io.d_word := dc.io.word
  io.d_words := dc.io.words
  io.d_words_valid := dc.io.words_valid
  io.d_hits := dc.io.hits
  io.d_error := ready && dErr

  // Replaying a fill and fetching the rest of its words do not prove
  // reuse. Promote this line only after a different instruction miss.
  ic.io.use := io.i_check && io.i_hit && iAddr(30, 5) =/= iLine(25, 0)
  dc.io.use := io.d_take && io.d_hit
  seq.io.i_victim := ic.io.victim
  seq.io.d_victim := dc.io.victim

  when(io.i_check && ready && !seq.io.take_i && !io.i_hit && !io.i_error) {
    wantI := true.B
    iLine := iAddr(31, 5)
  }
  // Track the candidate line until the request is pending. A late
  // qualification only sets wantD. The sequencer latches dLine on take.
  when(!wantD) { dLine := io.d_fill_line }
  when(io.d_fill) { wantD := true.B }
  when(seq.io.take_i || io.i_cancel) { wantI := false.B }
  when(seq.io.take_d) { wantD := false.B }
  when(seq.io.take_sync) { syncSeen := true.B }
  when(!io.sync) { syncSeen := false.B }
  when(io.i_check && io.i_error && !iAddr(31)) { errValid := false.B }
  when(io.d_take && io.d_error) { errValid := false.B }
  when(seq.io.failed) {
    errValid := true.B
    errI := seq.io.failed_i
    errLine := seq.io.failed_line
  }
}
