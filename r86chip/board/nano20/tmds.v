// DVI 1.0 section 3.2.2. The encoder accepts one component per pixel clock.
module tmds_channel(
    input pixel, reset, de, input [1:0] control, input [7:0] component,
    output reg [9:0] symbol
);
    function [3:0] ones(input [7:0] data);
        begin
            ones = {3'b0,data[0]}+{3'b0,data[1]}+{3'b0,data[2]}+{3'b0,data[3]}
                 + {3'b0,data[4]}+{3'b0,data[5]}+{3'b0,data[6]}+{3'b0,data[7]};
        end
    endfunction

    // Prefix parity implements XOR. XNOR complements the odd bits.
    wire [3:0] count = ones(component);
    wire use_xnor = count > 4 || (count == 4 && !component[0]);
    wire [7:0] parity;
    genvar i;
    generate for (i=0; i<8; i=i+1) begin: prefix
        assign parity[i] = ^component[i:0];
    end endgenerate
    reg [8:0] q, data;
    reg [2:0] c0, c1;
    reg [4:0] delta, disparity;
    wire invert = delta==0 || disparity==0 ? !data[8] : delta[4]==disparity[4];
    always @(posedge pixel) begin
        q <= {!use_xnor,parity ^ (use_xnor ? 8'haa : 8'h00)};
        data <= q;
        c0 <= {de,control};
        c1 <= c0;
        // Track half the signed disparity, including the two prefix bits.
        delta <= {1'b0,ones(q[7:0])} - 5'd4;
        if (reset || !c1[2]) begin
            disparity <= 0;
            case (c1[1:0])
                2'b00: symbol <= 10'b1101010100;
                2'b01: symbol <= 10'b0010101011;
                2'b10: symbol <= 10'b0101010100;
                2'b11: symbol <= 10'b1010101011;
            endcase
        end else begin
            symbol <= {invert,data[8],data[7:0] ^ {8{invert}}};
            disparity <= invert ? disparity - delta + {4'b0,data[8]}
                                : disparity + delta - {4'b0,!data[8]};
        end
    end
endmodule

// Recover RGB and raster timing from the words delivered to the serializers.
// The snapshot stays stable until the next vertical sync. This observes
// encoding and scanout, not the serializer, package or cable.
module dvi_monitor(
    input pixel, reset, input [9:0] blue, green, red,
    output reg toggle, output reg [127:0] snapshot
);
    function [7:0] decode(input [9:0] symbol);
        reg [7:0] d;
        begin
            d = symbol[7:0] ^ {8{symbol[9]}};
            decode = {d[7:1] ^ d[6:0] ^ {7{!symbol[8]}},d[0]};
        end
    endfunction

    // CRC-32/ISO-HDLC over R,G,B bytes in wire pixel order. Derive the
    // parallel XOR masks at elaboration so the feedback is one XOR tree.
    function [31:0] advance(input [31:0] d);
        reg [31:0] v;
        integer j;
        begin
            v = d;
            for (j=0; j<24; j=j+1)
                v = (v >> 1) ^ (v[0] ? 32'hedb88320 : 0);
            advance = v;
        end
    endfunction
    function [31:0] mask(input integer bit_index);
        integer j;
        reg [31:0] v;
        begin
            for (j=0; j<32; j=j+1) begin
                v = advance(32'd1 << j);
                mask[j] = v[bit_index];
            end
        end
    endfunction
    reg [23:0] rgb;
    reg [31:0] crc;
    wire [31:0] next_crc;
    genvar i;
    generate for (i=0; i<32; i=i+1) begin: checksum
        localparam [31:0] TAPS = mask(i);
        assign next_crc[i] = ^((crc ^ {8'b0,rgb}) & TAPS);
    end endgenerate

    localparam C00=10'b1101010100, C01=10'b0010101011, C10=10'b0101010100, C11=10'b1010101011;
    wire blank = green==C00 && red==C00;
    wire vs_low = blank && (blue==C00 || blue==C01);
    wire hs_low = blank && (blue==C00 || blue==C10);
    reg active,vs,hs;
    reg [20:0] ticks;
    reg [19:0] pixels;
    reg [10:0] lines;
    reg [31:0] frames;
    always @(posedge pixel) begin
        rgb <= {decode(blue),decode(green),decode(red)};
        active <= !blank;
        vs <= vs_low;
        hs <= hs_low;
        if (reset || (vs_low && !vs)) begin
            ticks <= 1;
            lines <= 0;
            pixels <= 0;
            crc <= ~32'b0;
            if (reset) begin
                toggle <= 0;
                frames <= 0;
                snapshot <= 0;
            end else begin
                toggle <= !toggle;
                frames <= frames + 1'b1;
                snapshot <= {lines,ticks,12'b0,pixels,~crc,frames};
            end
        end else begin
            ticks <= ticks + 1'b1;
            if (hs_low && !hs) lines <= lines + 1'b1;
            if (active) begin
                pixels <= pixels + 1'b1;
                crc <= next_crc;
            end
        end
    end
endmodule
