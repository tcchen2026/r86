package r86chip

import chisel3._
import chisel3.util._

// The one main-memory interface, independent of the RAM technology. A back
// end (HyperRAM, SPI/QSPI PSRAM, DDR, or block RAM) implements `Flipped`.
//
// A request names a word-aligned address and a burst of `beats + 1` words at
// ascending addresses; a back end may wrap or split it internally but answers
// in request order. One request is outstanding at a time.
//   Read:  the back end returns beats + 1 responses, `last` on the final one.
//   Write: the master supplies beats + 1 `w` words, then the back end returns
//          one response with `last`. A zero strobe leaves its byte unchanged.
// `error` on any response means the address is not backed; the master still
// drains the burst. Latency is unbounded and may differ per request, so slow
// serial RAM and DDR look the same here. Caches belong on the master side.
class RamRequest extends Bundle {
  val address = UInt(32.W)
  val write = Bool()
  val beats = UInt(8.W)
}

class RamWrite extends Bundle {
  val data = UInt(32.W)
  val strobes = UInt(4.W)
}

class RamResponse extends Bundle {
  val data = UInt(32.W)
  val last = Bool()
  val error = Bool()
}

class RamPort extends Bundle {
  val req = Decoupled(new RamRequest)
  val w = Decoupled(new RamWrite)
  val rsp = Flipped(Valid(new RamResponse))
}
