// GW2AR OSER10 uses a 5x DDR clock. D0 leaves the chip first.
module nano_serializer(
    input pixel, fast, reset,
    input [9:0] blue, green, red,
    output [3:0] tmds_p, tmds_n
);
    wire [39:0] words = {10'b0000011111,red,green,blue};
    genvar i;
    generate for (i=0; i<4; i=i+1) begin: lane
        wire [9:0] bits = words[i*10+:10];
        wire serial;
        OSER10 shift(
            .PCLK(pixel),.FCLK(fast),.RESET(reset),.Q(serial),
            .D0(bits[0]),.D1(bits[1]),.D2(bits[2]),.D3(bits[3]),.D4(bits[4]),
            .D5(bits[5]),.D6(bits[6]),.D7(bits[7]),.D8(bits[8]),.D9(bits[9]));
        TLVDS_OBUF driver(.I(serial),.O(tmds_p[i]),.OB(tmds_n[i]));
    end endgenerate
endmodule
