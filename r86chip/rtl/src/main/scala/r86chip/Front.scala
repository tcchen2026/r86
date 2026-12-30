package r86chip

import chisel3._
import chisel3.util._

class FrontWord extends Bundle {
  val pc = UInt(32.W)
  val word = UInt(32.W)
  val error = Bool()
  // Fetch already continued at `target` (a native word address) after this.
  val predicted = Bool()
  val target = UInt(30.W)
  // The target table had a row for this PC, with this counter.
  val hit = Bool()
  val counter = UInt(2.W)
  // Train the matching way, or the chosen victim on a miss.
  val way = Bool()
}

class FrontIO extends Bundle {
  // From the back end: start again at flush_target. Registered there.
  val flush = Input(Bool())
  val flush_target = Input(UInt(32.W))
  val stopped = Input(Bool())
  val i_addr = Output(UInt(32.W))
  val i_check = Output(Bool())
  val i_hit = Input(Bool())
  val i_word = Input(UInt(32.W))
  val i_error = Input(Bool())
  // Oldest fetched word; `take` removes it.
  val valid = Output(Bool())
  val head = Output(new FrontWord)
  val take = Input(Bool())
  // Training from the commit stage: write (or, with train_live low, remove)
  // the row of train_pc. For special targets the low counter bit
  // selects the return address (1) or opcode-indexed target (0).
  val train = Input(Bool())
  val train_pc = Input(UInt(32.W))
  val train_live = Input(Bool())
  val train_way = Input(Bool())
  val train_row = Input(UInt(33.W))
  val native_ra = Input(UInt(30.W))
  val opcode = Input(UInt(8.W))
  // Top of the guest return stack, for XJT.R.
  val ras_valid = Input(Bool())
  val ras_native = Input(UInt(30.W))
  // Event pulses for the testbench counters: decode-time prediction, rewind.
  val events = Output(UInt(2.W))
}

// Fetch and prediction. One address is presented to the instruction cache
// in F1 and its word arrives in F2. Fetch never waits for that
// answer: it goes on to the next address at once, and a miss rewinds to the
// missed address until the cache holds it. Words queue in a four-entry
// buffer whose head is the decode stage.
//
// Read two ways of valid, tag, return, local target and counter in block RAM
// one clock before the instruction cache. A match with the high counter bit set sends the next
// fetch to its target at no cost. Decode can redirect a cold JAL or predict
// XJT.R from the guest return stack. The back end checks all predictions
// and trains the table at commit.
class Front(indexBits: Int) extends Module {
  val io = IO(new FrontIO)
  val pc = RegInit("h1000".U(32.W))
  val f1Valid = RegInit(false.B)
  val rewind = RegInit(false.B)
  val rewindPC = Reg(UInt(32.W))
  val slots = Module(new LutRam(2, (new FrontWord).getWidth))
  val first = RegInit(0.U(2.W))
  val count = RegInit(0.U(3.W))
  require(indexBits >= 3 && indexBits <= 15)
  private val tagLow = indexBits + 2
  // A small table keeps both tag and target in a 36-bit row. Use the
  // current region for ordinary targets and the full ra for returns.
  // X checks the entire predicted PC, including any aliased high bits.
  private val region = if (indexBits <= 9) 22 else 23
  private val rowBits = region + 1
  val ways = Seq.fill(2)(new EpochTable(clock, indexBits, region - tagLow + rowBits,
    epochBits = 1))
  // Small configurations share a replacement hint across sets.
  // Aliasing changes only the victim when both full tags miss.
  private val hintBits = if (indexBits <= 9) math.min(indexBits, 6) else indexBits
  val (lastWay, recent, readable) = if (indexBits <= 9) {
    val hint = Module(new LutRam(hintBits, 1))
    (hint.io, RegNext(hint.io.read_data(0)), Wire(Bool()))
  } else {
    val hint = Module(new BlockRam(indexBits, 1))
    (hint.io, hint.io.read_data(0), hint.read_enable)
  }
  lastWay.clk := clock

  // Decode-time prediction on the head word.
  slots.io.clk := clock
  // Decode from a register. A queued successor and the first word
  // arriving into an empty slot are mutually exclusive.
  slots.io.read_addr := first + 1.U
  val head = Reg(new FrontWord)
  val headValid = count =/= 0.U
  // A stalled head may redirect fetch once. Retain that exact target
  // until decode accepts it, leaving the queue with one arrival port.
  val redirected = RegInit(false.B)
  val heldTarget = Reg(UInt(30.W))
  val word = head.word
  val jal = word(6, 0) === "h6f".U
  val ret = word(6, 0) === "h6b".U && word(14, 7) === 0.U && word(31, 20) === 1.U
  val direct = head.pc +
    Cat(Fill(11, word(31)), word(31), word(19, 12), word(20), word(30, 21), 0.U(1.W))
  val predictTarget = Mux(ret, Cat(io.ras_native, 0.U(2.W)), direct)
  val predict = headValid && !head.error && !head.predicted && !redirected && !io.flush && !io.stopped &&
    head.pc(1, 0) === 0.U && Mux(ret, io.ras_valid, jal && !word(21))

  // F1 matches the prediction for pc while the cache reads its word.
  val discard = io.flush || predict
  val good = f1Valid && !discard && !rewind
  // Ignore reads that coincide with training or the last reset write.
  // A block RAM has no portable same-address collision value.
  val sweeping = ways.head.sweeping
  val collision = RegNext(sweeping || !readable, true.B)
  val hits = ways.map(t => t.live && (t.payload >> rowBits) === pc(region - 1, tagLow))
  val row = Mux(hits.head, ways.head.payload, ways.last.payload)
  val rowHit = !collision && !sweeping && (hits.head || hits.last)
  // Use an empty way first. If both are live, at least one write to
  // this set has initialized lastWay since reset.
  val victim = ways.head.live && (!ways.last.live || !recent)
  // Store only native targets. A cold entry falls back to the last
  // target in the BTB. X validates every prediction before retirement.
  private val opBits = math.min(8, indexBits)
  val targets = Module(new LutRam(opBits, region - 1))
  targets.io.clk := clock
  targets.io.read_addr := io.opcode(opBits - 1, 0)
  targets.io.write_enable := sweeping || (io.train && io.train_live &&
    io.train_row(32) && !io.train_row(0))
  targets.io.write_addr := Mux(sweeping, ways.head.row(opBits - 1, 0), targets.io.read_addr)
  targets.io.write_data := Cat(!sweeping, io.train_row(region - 1, 2))
  val predictedOp = RegNext(targets.io.read_data)
  def dest(w: Int): UInt = {
    val data = ways(w).payload
    val local = Cat(pc(31, region), data(region - 1, 2))
    val jump = Cat(pc(31, region), predictedOp(region - 3, 0))
    val ret = data(region) && data(0)
    val byOp = data(region) && !data(0) && predictedOp(region - 2)
    Cat(Mux(ret, io.native_ra, Mux(byOp, jump, local)), 0.U(2.W))
  }
  val use0 = !collision && !sweeping && hits.head && ways.head.payload(1)
  val use1 = !collision && !sweeping && !hits.head && hits.last && ways.last.payload(1)
  val known = use0 || use1
  // F2 aligns the prediction with the cache read. A miss discards
  // both younger requests. Rewind from the PC that actually missed.
  val f2 = Reg(new FrontWord)
  val f2Valid = RegInit(false.B)
  val check = f2Valid && !discard
  val arrive = check && (io.i_hit || io.i_error)
  val missed = check && !io.i_hit && !io.i_error
  f2Valid := good && !missed
  f2.pc := pc
  f2.predicted := known
  f2.target := Mux(hits.head, dest(0), dest(1))(31, 2)
  f2.hit := rowHit
  f2.counter := row(1, 0)
  f2.way := !collision && !sweeping && !hits.head && (hits.last || victim)
  f2.word := DontCare
  f2.error := DontCare
  io.i_check := check
  io.events := Cat(missed, predict)

  // Reserve one slot per outstanding read, including the predictor.
  val room = count +& f2Valid.asUInt +& (f1Valid && !rewind).asUInt <= 3.U
  val launch = !io.stopped && (io.flush || (!predict && room))
  // The same PC holds the successor while stalled. Select the two
  // candidate targets in parallel with the tag checks.
  val advance = f1Valid && !rewind && !io.flush
  val next = Seq(
    io.flush -> io.flush_target,
    (!io.flush && rewind) -> rewindPC,
    (!io.flush && !rewind && !f1Valid) -> pc,
    (advance && !known) -> (pc + 4.U),
    (advance && use0) -> dest(0),
    (advance && use1) -> dest(1))
  val address = Mux1H(next)
  // Compare each candidate before selection. The final mux no longer
  // feeds a row comparator on the way back to the predictor read ports.
  def otherRow(a: UInt): Bool = if (indexBits <= 4) false.B
    else a(tagLow - 5, 2) =/= io.train_pc(tagLow - 5, 2)
  val separate = next.map { case (sel, a) => sel && otherRow(a) }.reduce(_ || _)
  io.i_addr := pc
  lastWay.read_addr := address(hintBits + 1, 2)
  for (t <- ways) t.readIndex := address(tagLow - 1, 2)
  f1Valid := launch
  pc := address
  when(launch) { rewind := false.B }
  when(missed) {
    rewind := true.B
    rewindPC := f2.pc
  }
  // A decode prediction uses the same registered redirect as a miss.
  // Keep the queue and direct target adder off the F1 RAM inputs.
  when(predict) {
    rewind := true.B
    rewindPC := predictTarget
  }
  when(io.flush) { rewind := false.B }

  // The buffer. A decode-time prediction keeps only the head.
  val last = first + count(1, 0)
  val take = io.take && headValid
  val incoming = WireDefault(f2)
  // Failed fetches have no instruction bytes. An uninitialized cache way
  // must not decode into an operand wait, a device request or a redirect.
  incoming.word := Mux(io.i_error, 0.U, io.i_word)
  incoming.error := io.i_error
  // Count alone makes the next head valid. Loading a bubble is harmless
  // and keeps the late hit and prediction checks off the wide enable.
  when(!headValid || take) {
    head := Mux(count > 1.U, slots.io.read_data.asTypeOf(new FrontWord), incoming)
  }
  slots.io.write_enable := arrive
  slots.io.write_addr := last
  slots.io.write_data := incoming.asUInt
  io.valid := headValid && !io.flush
  io.head := head
  when(predict || redirected) {
    io.head.predicted := true.B
    io.head.target := Mux(redirected, heldTarget, predictTarget(31, 2))
  }
  when(io.flush || take) {
    redirected := false.B
  }.elsewhen(predict) {
    redirected := true.B
    heldTarget := predictTarget(31, 2)
  }
  when(io.flush) {
    count := 0.U
  }.elsewhen(predict) {
    count := Mux(take, 0.U, 1.U)
    when(take) { first := first + 1.U }
  }.otherwise {
    count := count + arrive.asUInt - take.asUInt
    when(take) { first := first + 1.U }
  }

  lastWay.write_enable := io.train && !sweeping
  readable := !lastWay.write_enable || separate
  lastWay.write_addr := io.train_pc(hintBits + 1, 2)
  lastWay.write_data := io.train_way
  for ((t, i) <- ways.zipWithIndex) {
    t.separate := separate
    t.write := lastWay.write_enable && io.train_way === i.U
    t.writeLive := io.train_live && ((io.train_row(32) && io.train_row(0)) ||
      io.train_pc(31, region) === io.train_row(31, region))
    t.writeIndex := io.train_pc(tagLow - 1, 2)
    t.writePayload := Cat(io.train_pc(region - 1, tagLow), io.train_row(32), io.train_row(region - 1, 0))
  }
}
