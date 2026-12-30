package r86chip

import chisel3._
import chisel3.util._

class RamIO(addr: Int, width: Int) extends Bundle {
  val clk = Input(Clock())
  val read_addr = Input(UInt(addr.W))
  val read_data = Output(UInt(width.W))
  val write_enable = Input(Bool())
  val write_addr = Input(UInt(addr.W))
  val write_data = Input(UInt(width.W))
}

// Technology boundaries implemented in r86_ram.v.
class BlockRam(addr: Int, width: Int) extends ExtModule(Map(
  "ADDR" -> IntParam(addr), "WIDTH" -> IntParam(width)
)) {
  override def desiredName: String = "r86_blockram"
  val io = FlatIO(new RamIO(addr, width))
  val read_enable = IO(Input(Bool()))
  val read_valid = IO(Output(Bool()))
  // r86_ram.v maps the upper four address bits to physical columns.
  def separate: Bool = if (addr <= 4) false.B
    else io.read_addr(addr - 5, 0) =/= io.write_addr(addr - 5, 0)
}

class LutRam(addr: Int, width: Int) extends ExtModule(Map(
  "ADDR" -> IntParam(addr), "WIDTH" -> IntParam(width)
)) {
  override def desiredName: String = "r86_lutram"
  val io = FlatIO(new RamIO(addr, width))
}

// Direct-mapped table in block RAM. A table that only sweeps at reset
// needs just one epoch bit. `live` and `payload` describe the row presented on
// the previous clock edge. A row is live when its stored epoch equals the
// current one. Flush advances the epoch. Every row is zeroed after reset and
// whenever the epoch wraps, and the current epoch is never zero, so a dead or
// swept row cannot match. Users must not read, write or flush while `sweeping`.
class EpochTable(clock: Clock, indexBits: Int, payloadBits: Int, epochBits: Int = 8) {
  private val ram = Module(new BlockRam(indexBits, epochBits + payloadBits))
  // Zero marks a row invalid even after epoch wrap.
  val epoch = RegInit(1.U(epochBits.W))
  val row = RegInit(0.U(indexBits.W))
  val sweeping = RegInit(true.B)
  val readIndex = Wire(UInt(indexBits.W))
  val write = WireDefault(false.B)
  val writeLive = WireDefault(false.B)
  val writeIndex = Wire(UInt(indexBits.W))
  val writePayload = Wire(UInt(payloadBits.W))
  val flush = WireDefault(false.B)
  ram.io.clk := clock
  ram.io.read_addr := readIndex
  ram.io.write_enable := sweeping || write
  val separate = WireDefault(false.B)
  ram.read_enable := !ram.io.write_enable || (!sweeping && separate)
  ram.io.write_addr := Mux(sweeping, row, writeIndex)
  ram.io.write_data := Mux(sweeping || !writeLive, 0.U, Cat(epoch, writePayload))
  val live = ram.read_valid && ram.io.read_data(payloadBits + epochBits - 1, payloadBits) === epoch
  val payload = ram.io.read_data(payloadBits - 1, 0)
  when(sweeping) {
    row := row + 1.U
    when(row.andR) { sweeping := false.B }
  }
  when(flush) {
    when(epoch.andR) {
      epoch := 1.U
      sweeping := true.B
    }.otherwise { epoch := epoch + 1.U }
  }
}
