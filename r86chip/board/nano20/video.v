// Nano indexed scanout. The only multi-bit control crossing is held
// until acknowledged. Gray pointers transfer complete 32-byte bursts.
module nano_video(
    input clk, reset, pixel, preset, loading,
    input put, mode_write, input [31:0] payload, output ready,
    output fetch, urgent, output [17:0] line, input valid, input [31:0] word,
    input waiting, output [511:0] status,
    output [9:0] blue, green, red
);
    // A write owns the mailbox until the pixel domain consumes it.
    reg sent,ack;
    reg [32:0] message;
    reg [1:0] request_sync,ack_sync,loading_sync,online_sync;
    assign ready = ack_sync[1]==sent && online_sync[1];
    always @(posedge clk) begin
        ack_sync <= {ack_sync[0],ack};
        online_sync <= {online_sync[0],!preset};
        if (reset) sent <= 0;
        else if (put) begin
            message <= {mode_write,payload};
            sent <= !sent;
        end
    end

    reg [30:0] pending,mode;
    wire received = request_sync[1]!=ack;
    always @(posedge pixel) begin
        request_sync <= {request_sync[0],sent};
        loading_sync <= {loading_sync[0],loading};
        if (preset) ack <= 0;
        else if (received) ack <= request_sync[1];
        if (preset || loading_sync[1]) pending <= 0;
        else if (received && message[32]) pending <= message[30:0];
    end

    // DMT 1024x768 negative sync, 64.8 MHz. Center smaller pictures.
    reg [10:0] x;
    reg [9:0] y;
    // Cross a registered level. A combinational decode of the binary
    // row counter can glitch when several bits change on the same edge.
    reg flush;
    always @(posedge pixel) begin
        if (preset) begin
            x <= 0;
            y <= 768;
            flush <= 1;
            mode <= 0;
        end else begin
            x <= x==1343 ? 11'd0 : x+11'd1;
            if (x==1343) begin
                y <= y==805 ? 10'd0 : y+10'd1;
                flush <= y>=767 && y<799;
            end
            if (x==0 && y==780) mode <= pending;
        end
    end
    wire [9:0] height = mode[15:6];
    wire [10:0] left = 11'd512 - {1'b0,mode[5:0],4'b0};
    wire [9:0] top = (10'd768-height) >> 1;
    wire [10:0] sx = x - left;
    wire [9:0] sy = y - top;
    wire picture = sx[10:5]<mode[5:0] && sy<height;

    // Eight bursts of distributed RAM. The producer publishes a burst
    // after word 7. The consumer releases it after pixel 31. Both stop
    // during vertical blank for much longer than a burst plus CDC delay.
    function [3:0] gray(input [3:0] count);
        begin gray = count ^ (count >> 1); end
    endfunction
    function [3:0] binary(input [3:0] g);
        begin binary = {g[3],^g[3:2],^g[3:1],^g}; end
    endfunction
    reg [3:0] read_count,read_gray,write_gray;
    reg [3:0] read_meta,read_synced,write_meta,write_synced;
    reg [6:0] write_count;
    reg [1:0] flush_sync;
    reg [15:0] address;
    reg enabled;
    wire [3:0] used = write_count[6:3] - binary(read_synced);
    assign fetch = enabled && !flush_sync[1] && !address[15] && !used[3];
    assign urgent = used<=3;
    assign line = {3'b011,address[14:0]}; // 0x300000..0x3fffff only
    always @(posedge clk) begin
        flush_sync <= {flush_sync[0],flush};
        read_meta <= read_gray;
        read_synced <= read_meta;
        if (reset || flush_sync[1]) begin
            write_count <= 0;
            write_gray <= 0;
            // The mode changes only in the middle of the flush interval.
            address <= {1'b0,mode[30:16]};
            enabled <= !reset && mode!=0;
        end else if (valid) begin
            write_count <= write_count + 1'b1;
            if (write_count[2:0]==7) begin
                write_gray <= gray(write_count[6:3]+1'b1);
                address <= address + 1'b1;
            end
        end
    end

    wire [31:0] pixels;
    r86_lutram #(.ADDR(6),.WIDTH(32)) fifo(
        clk,{read_count[2:0],sx[4:2]},pixels,valid,write_count[5:0],word);
    reg [23:0] shift;
    reg [7:0] index;
    wire [23:0] color;
    r86_lutram #(.ADDR(8),.WIDTH(24)) palette(
        pixel,index,color,received && !message[32],message[31:24],message[23:0]);
    wire empty = read_gray==write_synced;
    reg starved,visible;
    reg [2:0] timing;
    reg [23:0] rgb;
    always @(posedge pixel) begin
        write_meta <= write_gray;
        write_synced <= write_meta;
        if (preset || flush) begin
            read_count <= 0;
            read_gray <= 0;
            starved <= 0;
        end else if (picture && !starved) begin
            if (empty) starved <= 1;
            else if (sx[4:0]==31) begin
                read_count <= read_count + 1'b1;
                read_gray <= gray(read_count + 1'b1);
            end
        end
        if (sx[1:0]==0) begin
            index <= pixels[7:0];
            shift <= pixels[31:8];
        end else begin
            index <= shift[7:0];
            shift <= shift >> 8;
        end
        visible <= picture && !empty && !starved;
        rgb <= visible ? color : 24'b0;
        timing <= {x<1024 && y<768,!(y>=771 && y<777),!(x>=1048 && x<1184)};
    end
    reg [2:0] delayed;
    always @(posedge pixel) delayed <= timing;
    tmds_channel b(pixel,preset,delayed[2],delayed[1:0],rgb[23:16],blue);
    tmds_channel g(pixel,preset,delayed[2],2'b0,rgb[15:8],green);
    tmds_channel r(pixel,preset,delayed[2],2'b0,rgb[7:0],red);

    wire toggle;
    wire [127:0] snapshot;
    dvi_monitor monitor(pixel,preset,blue,green,red,toggle,snapshot);
    reg [31:0] scans,underruns;
    reg [31:0] first_empty,last_empty;
    reg [30:0] shown;
    wire [31:0] position = {scans[10:0],y,x};
    always @(posedge pixel) begin
        if (preset || loading_sync[1]) begin
            scans <= 0;
            underruns <= 0;
            first_empty <= 0;
            last_empty <= 0;
            shown <= 0;
        end else if (x==0 && y==768) begin
            shown <= mode;
            if (mode!=0) scans <= scans+1'b1;
            if (starved) underruns <= underruns+1'b1;
        end else if (!flush && picture && empty && !starved) begin
            if (underruns==0) first_empty <= position;
            last_empty <= position;
        end
    end
    reg [2:0] tick_sync;
    reg [287:0] report;
    reg [63:0] stalls;
    reg [31:0] bursts;
    always @(posedge clk) begin
        tick_sync <= {tick_sync[1:0],toggle};
        if (reset) report <= 0;
        else if (tick_sync[2]!=tick_sync[1])
            report <= {last_empty,first_empty,1'b0,shown,underruns,scans,snapshot};
        if (reset || loading) begin
            stalls <= 0;
            bursts <= 0;
        end else begin
            if (waiting) stalls <= stalls+1'b1;
            if (valid && write_count[2:0]==7) bursts <= bursts+1'b1;
        end
    end
    assign status = {64'b0,report[287:224],stalls,bursts,report[223:0],31'b0,online_sync[1],32'h31495644};
endmodule
