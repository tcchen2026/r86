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
  // the row of train_pc. A jump always writes counter 3.
  val train = Input(Bool())
  val train_pc = Input(UInt(32.W))
  val train_live = Input(Bool())
  val train_way = Input(Bool())
  val train_row = Input(UInt(33.W))
  val native_ra = Input(UInt(30.W))
  // Top of the guest return stack, for XJT.R.
  val ras_valid = Input(Bool())
  val ras_native = Input(UInt(30.W))
  // Event pulses for the testbench counters: decode-time prediction, rewind.
  val events = Output(UInt(2.W))
}

// Fetch and prediction. One address is presented to the instruction cache
// per clock and its word arrives in the next (F1). Fetch never waits for that
// answer: it goes on to the next address at once, and a miss rewinds to the
// missed address until the cache holds it. Words queue in a four-entry
// buffer whose head is the decode stage.
//
// Read two ways of valid, tag18, return, target30, counter2 in block RAM alongside
// instruction fetch. A match with the high counter bit set sends the next
// fetch to its target at no cost. Rows for JAL are
// written when decode first sees one (two clocks, as is XJT.R predicted by
// the top of the guest return stack); rows for conditional branches and JALR
// are written by the back end. Every prediction is only a hint that the back
// end checks.
class Front extends Module {
  val io = IO(new FrontIO)
  val pc = RegInit("h1000".U(32.W))
  val f1Valid = RegInit(false.B)
  val npc = RegInit("h1000".U(32.W))
  val rewind = RegInit(false.B)
  val rewindPC = Reg(UInt(32.W))
  val slots = Module(new LutRam(2, (new FrontWord).getWidth))
  val first = RegInit(0.U(2.W))
  val count = RegInit(0.U(3.W))
  private val indexBits = 12
  private val tagLow = indexBits + 2
  val ways = Seq.fill(2)(new EpochTable(clock, indexBits, 32 - tagLow + io.train_row.getWidth, epochBits = 1))
  val lastWay = Module(new BlockRam(indexBits, 1))
  lastWay.io.clk := clock

  // Decode-time prediction on the head word.
  slots.io.clk := clock
  slots.io.read_addr := first
  val head = slots.io.read_data.asTypeOf(new FrontWord)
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
    head.pc(1, 0) === 0.U && Mux(ret, io.ras_valid, jal && direct(1, 0) === 0.U)

  // F1: the word for `pc`, and the table's row for it.
  val good = f1Valid && !io.flush && !rewind && !predict
  // Ignore reads that coincide with training or the last reset write.
  // A block RAM has no portable same-address collision value.
  val sweeping = ways.head.sweeping
  // For a valid F1 word, pc already holds the exact read address.
  // Compare here to keep the collision test off the fetch address adder.
  val trained = RegNext(lastWay.io.write_enable, false.B)
  val trainedSet = RegNext(lastWay.io.write_addr)
  val collision = RegNext(sweeping, true.B) || (trained && pc(tagLow - 1, 2) === trainedSet)
  val hits = ways.map(t => t.live && (t.payload >> io.train_row.getWidth) === pc(31, tagLow))
  val row = Mux(hits.head, ways.head.payload, ways.last.payload)
  val rowHit = !collision && !sweeping && (hits.head || hits.last)
  // Use an empty way first. If both are live, at least one write to
  // this set has initialized lastWay since reset.
  val victim = ways.head.live && (!ways.last.live || !lastWay.io.read_data(0))
  val rowTarget = Mux(row(32), io.native_ra, row(31, 2))
  val known = good && rowHit && row(1)
  val arrive = good && (io.i_hit || io.i_error)
  val missed = good && !io.i_hit && !io.i_error
  io.i_check := good
  io.events := Cat(missed, predict)

  val room = Mux(rewind, count <= 3.U, count +& f1Valid.asUInt <= 3.U)
  val launch = !io.stopped && (io.flush || predict || room)
  val address = Mux(io.flush, io.flush_target, Mux(predict, predictTarget,
    Mux(rewind, rewindPC, Mux(known, Cat(rowTarget, 0.U(2.W)), npc))))
  io.i_addr := address
  lastWay.io.read_addr := address(tagLow - 1, 2)
  for (t <- ways) t.readIndex := lastWay.io.read_addr
  f1Valid := launch
  when(launch) {
    pc := address
    npc := address + 4.U
    rewind := false.B
  }.elsewhen(known) { npc := Cat(rowTarget, 0.U(2.W)) }
  when(missed) {
    rewind := true.B
    rewindPC := pc
  }
  when(io.flush || predict) { rewind := false.B }

  // The buffer. A decode-time prediction keeps only the head.
  val last = first + count(1, 0)
  val take = io.take && headValid
  val incoming = Wire(new FrontWord)
  incoming.pc := pc
  // Failed fetches have no instruction bytes. An uninitialized cache way
  // must not decode into an operand wait, a device request or a redirect.
  incoming.word := Mux(io.i_error, 0.U, io.i_word)
  incoming.error := io.i_error
  incoming.predicted := known
  incoming.target := rowTarget
  incoming.hit := rowHit
  incoming.counter := row(1, 0)
  incoming.way := !collision && !sweeping && !hits.head && (hits.last || victim)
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

  // The back end's training has the write port first; a JAL seen at decode
  // is learned when the port is free.
  val learn = predict && !ret
  val way = Mux(io.train, io.train_way, head.way)
  lastWay.io.write_enable := (io.train || learn) && !sweeping
  lastWay.io.write_addr := Mux(io.train, io.train_pc(tagLow - 1, 2), head.pc(tagLow - 1, 2))
  lastWay.io.write_data := way
  val payload = Mux(io.train, Cat(io.train_pc(31, tagLow), io.train_row),
    Cat(head.pc(31, tagLow), false.B, direct(31, 2), 3.U(2.W)))
  for ((t, i) <- ways.zipWithIndex) {
    t.write := lastWay.io.write_enable && way === i.U
    t.writeLive := !io.train || io.train_live
    t.writeIndex := lastWay.io.write_addr
    t.writePayload := payload
  }
}
