package r86chip

import chisel3._
import chisel3.util._

// Wires/state inside Core, not another execution engine or an instruction ROM.
// XEA32's bounded sequence is SIB, displacement (one/two beats), base, index.
// RF operands and published proofs are held by the one execute slot throughout.
case class Ea32Signals(request: Bool, address: UInt, done: Bool, hit: Bool,
  fault: Bool, badAddress: UInt, offset: UInt, info: UInt, fetchIndex: UInt)

object Ea32 {
  def apply(active: Bool, finish: Bool, modrm: UInt, start: UInt,
    configured: Bool, registers: UInt, contextOk: Bool,
    cursor: Bool, narrow: Bool, windowFirst: UInt, windowBias: UInt, windowLen: UInt,
    csBase: UInt, csLimit: UInt, csExecute: Bool,
    slot: UInt, valid: UInt,
    ready: Bool, data: UInt, error: Bool): Ea32Signals = {

    val initial = 0.U(3.W)
    val afterSib = 1.U(3.W)
    val dispSecond = 2.U(3.W)
    val readBase = 3.U(3.W)
    val readIndex = 4.U(3.W)
    val phase = RegInit(initial)
    val sib = Reg(UInt(8.W))
    val firstWord = Reg(UInt(32.W))
    val accumulator = Reg(UInt(32.W))

    val mode = modrm(7, 6)
    val rm = modrm(2, 0)
    val hasSib = !narrow && rm === 4.U
    // Word addressing uses BX/BP with SI/DI, or a single base.
    // Mod 00 r/m 6 is a direct word displacement.
    val wordBase = MuxLookup(rm, 3.U(3.W))(Seq(
      2.U -> 5.U, 3.U -> 5.U, 4.U -> 6.U, 5.U -> 7.U, 6.U -> 5.U))
    val base = Mux(narrow, wordBase, Mux(hasSib, sib(2, 0), rm))
    val index = Mux(narrow, Cat(3.U(2.W), rm(0)), sib(5, 3))
    val scale = Mux(narrow, 0.U, sib(7, 6))
    val hasBase = mode =/= 0.U || Mux(narrow, rm =/= 6.U, base =/= 5.U)
    val hasIndex = Mux(narrow, !rm(2), hasSib && index =/= 4.U)
    val dispBytes = Mux(mode === 1.U, 1.U(3.W),
      Mux(mode === 2.U || !hasBase, Mux(narrow, 2.U, 4.U), 0.U(3.W)))
    val needSib = phase === initial && hasSib
    val choose = (phase === initial || phase === afterSib) && !needSib
    val needDisp = (choose && dispBytes =/= 0.U) || phase === dispSecond
    val needBase = (choose && dispBytes === 0.U && hasBase) || phase === readBase
    val needIndex = phase === readIndex
    val codeRead = needSib || needDisp

    // SIB and displacement must share the first byte's page. Compute its
    // address and the remaining CS span once, before selecting a fetch row.
    // Check the SIB first: even a rejected displacement must not mask its fault.
    val prepared = RegNext(active && !finish, false.B)
    val prepare = active && !prepared
    val first = RegEnable(Mux(cursor, windowBias, csBase) + start, prepare)
    val offsetInWindow = RegEnable(start - windowFirst, prepare)
    val span = RegEnable(csLimit -& start, prepare)
    // A cursor spans at most one page. Reject distant offsets before
    // interpreting the low twelve bits as a byte count.
    val available = windowLen -& offsetInWindow(11, 0)
    val inside = !offsetInWindow(31, 12).orR && !available(13)
    def room(extra: Int): Bool =
      first(11, 0) <= (4095 - extra).U &&
        Mux(cursor, inside && available(12, 0) > extra.U,
          !span(32) && span(31, 0) >= extra.U)
    val fits = Mux(needSib, room(0), Mux(mode === 1.U,
      Mux(hasSib, room(1), room(0)), Mux(narrow, room(1), Mux(hasSib, room(4), room(3)))))
    val translated = csExecute && valid(first(13, 12)) &&
      slot(38, 21) === first(31, 14) && slot(0)
    val codeOk = fits && Mux(cursor, first.orR && !first(31), translated)
    val codeNative = Cat(Mux(cursor, first(31, 12), slot(20, 1)),
      first(11, 0) + (hasSib && !needSib))
    val gprNative = registers + Cat(Mux(needIndex, index, base), 0.U(2.W))
    val address = Mux(codeRead,
      Cat(codeNative(31, 12), Mux(phase === dispSecond,
        codeNative(11, 2) + 1.U, codeNative(11, 2)), 0.U(2.W)), gprNative)
    val allowed = configured && (cursor || contextOk)
    val rejected = !allowed || (codeRead && !codeOk)
    val running = active && (!codeRead || prepared)
    val request = running && !rejected && (codeRead || needBase || needIndex)
    // A response is for the previously accepted request. Its phase and
    // operands are held through this edge. Do not requalify the reply.
    val fault = ready && error
    val succeed = ready && !error

    // A second displacement beat always reports the first byte's native
    // address. Unknown payload registers are selected only after their fill.
    val badAddress = Mux(codeRead, codeNative, gprNative)
    val shifted = (Cat(data, Mux(phase === dispSecond, firstWord, data)) >>
      Cat(codeNative(1, 0), 0.U(3.W)))(31, 0)
    val dispValue = Mux(dispBytes === 1.U,
      Cat(Fill(24, shifted(7)), shifted(7, 0)), shifted)
    val splitDisp = (dispBytes === 4.U && codeNative(1, 0) =/= 0.U) ||
      (dispBytes === 2.U && codeNative(1, 0) === 3.U)
    val dispComplete = needDisp && (phase === dispSecond || !splitDisp)
    val finalRead = (dispComplete && !hasBase && !hasIndex) ||
      (needBase && !hasIndex) || needIndex
    val hit = succeed && finalRead
    val done = (running && rejected) || fault || hit
    // Base and index reads never coincide. Accumulate both through
    // one adder, starting at zero for a base without a displacement.
    // The request is registered before the response. Decode the adder
    // controls with the address, leaving only shift and add on return.
    val clear = RegEnable(needBase && dispBytes === 0.U, request)
    val shift = RegEnable(Mux(needIndex, scale, 0.U), request)
    val sum = Mux(clear, 0.U, accumulator) + (data << shift)(31, 0)
    val result = Mux(RegEnable(codeRead, request), dispValue, sum)
    val offset = Mux(narrow, result(15, 0), result)
    val length = dispBytes + hasSib.asUInt
    val defaultSs = hasBase && (base === 4.U || base === 5.U)
    val info = Mux(hit, Cat(0.U(28.W), length, defaultSs), "hffffffff".U)

    when(succeed) {
      when(needSib) {
        sib := shifted(7, 0)
        phase := afterSib
      }.elsewhen(needDisp) {
        when(!dispComplete) {
          firstWord := data
          phase := dispSecond
        }.otherwise {
          accumulator := dispValue
          phase := Mux(hasBase, readBase, readIndex)
        }
      }.elsewhen(needBase) {
        accumulator := sum
        phase := readIndex
      }
    }
    // Clear on the retiring/faulting edge, including when another XEA32 is
    // issued immediately. Merely waiting for inactive would reuse old state.
    when(finish || !active) { phase := initial }
    Ea32Signals(request, address, done, hit, fault, badAddress, offset, info, first(13, 12))
  }
}
