package r86chip

import chisel3._
import chisel3.util._

// Combinational execution of the original custom-0 word, not an internal
// instruction stream. State/publication live in Core. The Rust ISS rv32.rs
// defines lanes, encodings, carry/borrow and the deterministic undefined AF.
object XFlags {
  def alu(a: UInt, b: UInt, lane: UInt, control: UInt, incoming: UInt): (UInt, UInt) = {
    val kind = control(2, 0)
    val mask = Mux(lane === 0.U, "hffffffff".U(32.W),
      Mux(lane === 1.U, "h0000ffff".U(32.W), "h000000ff".U(32.W)))
    // High bytes only affect the bottom eight ALU inputs. Let the
    // other bits propagate freely until lane merge and the zero test.
    def select(v: UInt, high: Bool): UInt =
      Cat(v(31, 8), Mux(high, v(15, 8), v(7, 0)))
    val selected = select(a, lane === 3.U)
    val lhs = Mux(kind === 7.U, 0.U(32.W), selected)
    val rhs = Mux(kind === 7.U, selected, select(b, control(4)))
    val subtract = kind === 3.U || kind === 5.U || kind === 7.U
    val logic = kind === 1.U || kind === 4.U || kind === 6.U
    val carry = (kind === 2.U || kind === 3.U) && incoming(0)
    // Bit 32 is the full-width carry. At a narrow boundary the XOR
    // of the two original operands and the sum gives carry for ADD
    // and borrow for SUB, even with unrelated bits above the lane.
    val sum = Cat(0.U(1.W), lhs) + Cat(0.U(1.W), Mux(subtract, ~rhs, rhs)) +
      Mux(subtract, !carry, carry).asUInt
    val raw = MuxLookup(kind, sum(31, 0))(Seq(
      1.U -> (lhs | rhs), 4.U -> (lhs & rhs), 6.U -> (lhs ^ rhs)))
    val result = raw & mask
    def sign(x: UInt): Bool = Mux(lane === 0.U, x(31), Mux(lane === 1.U, x(15), x(7)))
    val edges = lhs ^ rhs ^ sum(31, 0)
    val rawCarry = Mux(lane === 0.U, sum(32) ^ subtract, Mux(lane === 1.U, edges(16), edges(8)))
    val cf = Mux(control(5), incoming(0), !logic && rawCarry)
    val pf = !result(7, 0).xorR
    val af = !logic && edges(4)
    val zf = result === 0.U
    val sf = sign(result)
    val of = !logic && sign((lhs ^ result) & Mux(subtract, lhs ^ rhs, ~(lhs ^ rhs)))
    val flags = (cf.asUInt | (pf.asUInt << 2) | (af.asUInt << 4) |
      (zf.asUInt << 6) | (sf.asUInt << 7) | (of.asUInt << 11)).pad(32)
    (Mux(control(6), rhs, raw), flags)
  }

  // One lane writeback for XMERGE, XALU and XSH. Ordinary RV shifts
  // and XALUI always select lane zero.
  def merge(a: UInt, result: UInt, lane: UInt): UInt =
    Cat(Mux(lane === 0.U, result(31, 16), a(31, 16)),
      Mux(lane === 3.U, result(7, 0), Mux(lane === 2.U, a(15, 8), result(15, 8))),
      Mux(lane === 3.U, a(7, 0), result(7, 0)))

  // One 32-bit funnel for RV and x86. Repeat the selected lane for a
  // rotate, sign extend it for SAR, zero extend it for SHL and SHR.
  // A narrow SHL carries into bit 8 or 16 of the unmasked result.
  def shift(a: UInt, count: UInt, kind: UInt, lane: UInt, incoming: UInt): (UInt, UInt) = {
    val left = kind === 0.U || kind === 3.U
    val rotate = kind === 3.U || kind === 4.U
    val byte = Mux(lane === 3.U, a(15, 8), a(7, 0))
    val sign = Mux(lane(1), byte(7), Mux(lane(0), a(15), a(31)))
    val extend = kind === 2.U && sign
    val half = Cat(Mux(lane(1), Mux(rotate, byte, Fill(8, extend)), a(15, 8)), byte)
    val src = Cat(Mux(lane === 0.U, a(31, 16), Mux(rotate, half, Fill(16, extend))), half)
    val x = Mux(left, Reverse(src), src)
    val fill = Mux(rotate, x, Fill(32, extend))
    val funnel = (Cat(fill, x, 0.U(1.W)) >> count)(32, 0)
    val result = Mux(left, Reverse(funnel(32, 1)), funnel(32, 1))
    val cf = Mux(kind === 0.U && lane.orR, Mux(lane(1), result(8), result(16)), funnel(0))
    val sf = Mux(lane(1), result(7), Mux(lane(0), result(15), result(31)))
    val of = Mux(left, cf ^ sf, Mux(rotate, result(31) ^ result(30),
      kind === 1.U && count === 1.U && sign))
    val pf = !result(7, 0).xorR
    val zf = !result(7, 0).orR && (lane(1) || !result(15, 8).orR) &&
      (lane.orR || !result(31, 16).orR)
    val status = (pf.asUInt << 2) | (zf.asUInt << 6) | (sf.asUInt << 7)
    val flags = Mux(rotate, incoming & "h0d4".U, status) | cf.asUInt | (of.asUInt << 11)
    (result, flags.pad(32))
  }

  def condition(cc: UInt, flags: UInt): Bool = {
    val cf = flags(0); val pf = flags(2); val zf = flags(6)
    val sf = flags(7); val of = flags(11)
    val paired = VecInit(Seq(of, cf, zf, cf || zf, sf, pf, sf ^ of, zf || (sf ^ of)))
    paired(cc(3, 1)) ^ cc(0)
  }
}
