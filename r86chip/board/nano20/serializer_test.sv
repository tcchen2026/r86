// Check the divider, bit order and lane alignment with Gowin's GW2A models.
// A counter and two distinct transforms exercise every ten-bit symbol.
`timescale 1ps/1ps
module serializer_test;
    reg source = 0, reset = 1, enable = 0;
    wire fast, pixel;
    wire [3:0] plus, minus;
    reg [9:0] blue, green, red;
    GSR GSR(.GSRI(1'b1));
    DHCEN gate(.CLKIN(source), .CLKOUT(fast), .CE(!enable));
    CLKDIV #(.DIV_MODE("5")) divider(
        .HCLKIN(fast), .RESETN(!reset), .CALIB(1'b0), .CLKOUT(pixel));
    nano_serializer dut(pixel, fast, reset, blue, green, red, plus, minus);
    always #1543 source = !source;

    integer sent = 0, checked = 0, pos = 0;
    reg locked = 0, previous;
    reg [9:0] b, g, r, c, expected;
    always @(negedge pixel) begin
        blue <= sent[9:0];
        green <= sent[9:0] ^ 10'h35a;
        red <= ~sent[9:0];
        sent <= sent + 1;
    end

    // Align on the forwarded clock. Sample once per DDR bit after settling.
    always @(fast) begin
        #200;
        if (sent > 20) begin
            if (^plus === 1'bx || plus !== ~minus) $fatal(1, "invalid differential output");
            if (plus[3] && !previous) begin
                if (locked) begin
                    if (checked == 0) expected = b;
                    if (pos != 10 || c !== 10'h01f || b !== expected ||
                        g !== (expected ^ 10'h35a) || r !== ~expected)
                        $fatal(1, "symbol %d length %d BGR CLK %h %h %h %h", checked, pos, b, g, r, c);
                    expected = expected + 1'b1;
                    checked = checked + 1;
                end
                pos = 0;
                locked = 1;
            end
            if (locked) begin
                if (pos >= 10) $fatal(1, "missing forwarded clock edge");
                {c[pos], r[pos], g[pos], b[pos]} = plus;
                pos = pos + 1;
            end
            previous = plus[3];
        end
    end

    initial begin
        #50000 reset = 0;
        #120000 enable = 1;
        #20000000;
        if (checked < 1024) $fatal(1, "incomplete serial output");
        $display("PASS %0d four-lane symbols", checked);
        $finish;
    end
endmodule
