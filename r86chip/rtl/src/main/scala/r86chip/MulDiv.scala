package r86chip

import chisel3._
import chisel3.util._

class MulDivIO extends Bundle {
  val start = Input(Bool())
  // Drop the operation in progress; its instruction was squashed.
  val abort = Input(Bool())
  val operation = Input(UInt(3.W))
  val a = Input(UInt(32.W))
  val b = Input(UInt(32.W))
  val done = Output(Bool())
  val result = Output(UInt(32.W))
}

// Radix-256 multiplication and binary restoring division share a 64-bit
// partial result and the final sign correction.
class MulDiv extends Module {
  val io = IO(new MulDivIO)
  val busy = RegInit(false.B)
  val finish = RegInit(false.B)
  val result = RegInit(0.U(32.W))
  val op = Reg(UInt(3.W))
  val count = Reg(UInt(5.W))
  val negative = Reg(Bool())
  val operand = Reg(UInt(32.W))
  // High half holds the partial product or remainder. Low half shifts
  // out the multiplier or shifts in quotient bits.
  val pair = Reg(UInt(64.W))

  val signA = io.a(31) && (io.operation === 1.U || io.operation === 2.U ||
    io.operation === 4.U || io.operation === 6.U)
  val signB = io.b(31) && (io.operation === 1.U || io.operation === 4.U || io.operation === 6.U)
  val magnitudeA = Mux(signA, 0.U(32.W) - io.a, io.a)
  val magnitudeB = Mux(signB, 0.U(32.W) - io.b, io.b)

  // Before the last division round at most 31 dividend bits have
  // entered the remainder. The extra subtraction bit records borrow.
  val divide = op(2)
  val trial = pair(62, 31)
  val diff = trial -& operand
  val nextDivision = Cat(Mux(diff(32), trial, diff(31, 0)), pair(30, 0), !diff(32))

  // Consume one byte per round. Even 255 times the largest operand
  // plus the largest high half fits in 40 bits.
  val sum = operand * pair(7, 0) + pair(63, 32)
  val nextProduct = Cat(sum, pair(31, 8))

  finish := false.B
  when(io.start && !busy) {
    op := io.operation
    count := Mux(io.operation(2), 0.U, (32 - 4).U)
    negative := Mux(io.operation(2, 1) === 3.U, signA, signA ^ signB)
    when(io.operation(2) && io.b === 0.U) {
      pair := Cat(io.a, "hffffffff".U(32.W))
      negative := false.B
      finish := true.B
    }.otherwise {
      busy := true.B
      pair := Cat(0.U(32.W), magnitudeA)
      operand := magnitudeB
    }
  }.elsewhen(busy) {
    pair := Mux(divide, nextDivision, nextProduct)
    count := count + 1.U
    when(count.andR) {
      busy := false.B
      finish := true.B
    }
  }
  // Sign correction shares one adder. Negating the high product adds
  // the carry from the low half only when that half is zero.
  val high = Mux(divide, op(1), op =/= 0.U)
  val raw = Mux(high, pair(63, 32), pair(31, 0))
  val carry = divide || pair(31, 0) === 0.U
  when(finish) { result := Mux(negative, ~raw + carry.asUInt, raw) }
  when(io.abort) {
    busy := false.B
    finish := false.B
  }
  io.done := RegNext(finish && !io.abort, false.B)
  io.result := result
}
