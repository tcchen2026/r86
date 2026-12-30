// Shared RV32 system, SDRAM bridge, disk service and UART monitor.
    localparam SECTORS = 1 << (ADDR_BITS - 9);
    wire req,ready,wr,wvalid,wready,rsp,last,error;
    wire [31:0] addr,wdata,rdata;
    wire [7:0] beats;
    wire [3:0] mask;
    wire dev,dev_ready,dev_error;
    wire [31:0] dev_addr,dev_data;
    wire [3:0] dev_mask;
    wire trapped,synced,retire;
    wire [31:0] trap_pc,trap_value,pc,word;
    wire [3:0] cause;
    reg hold,cache_clean;

    wire [7:0] op;
    wire [31:0] arg,count;
    wire command,mem_idle,mem_done,mem_put,disk_put;
    wire [6:0] mem_rd,mem_wr;
    wire [9:0] disk_index;
    wire [31:0] in_word,mem_word,lba;
    wire [2:0] disk_state,disk_hits;
    // The last write or flush can be outstanding when EBREAK retires.
    // Keep its sector buffer available until the host acknowledges it.
    wire drained = cache_clean && disk_state!=2 && disk_state!=3;
    wire running = !hold && !drained;
    reg [7:0] result;
    reg finish;
    wire [511:0] status;
    localparam BUFFER_BITS = ADDR_BITS == 23 ? 9 : 10;
    tang_link #(.MHZ(MHZ), .BUFFER_BITS(BUFFER_BITS)) link(
        clk,reset,uart_rx,uart_tx,op,arg,count,command,finish,result,status,
        !running || disk_state==1 || disk_state==2 || disk_state==3,
        running && disk_state!=1,running ? disk_index : {3'b0,mem_rd},in_word,
        mem_put || disk_put,running ? disk_index[6:0] : mem_wr,
        running ? dev_data : mem_word);

    // A stop discards CPU state and dirty lines. An EBREAK drains them.
    wire mem_op = op==1 || op==2 || op==3;
    wire legal = arg<SECTORS && count!=0 && count<=SECTORS-arg && (op==3 || count==1);
    wire mem_select = command && mem_op && !running && sd_ready && legal;
    wire stop = command && op==8 && mem_idle;
    always @* begin
        result = 0;
        finish = 1;
        case (op)
            0: result = 0;
            1,2,3: begin
                if (!legal) result = 3;
                else if (running || !sd_ready) result = 2;
                else finish = mem_done;
            end
            4: if (!hold || !sd_ready) result = 2;
            5: if (!running || disk_state!=1 || lba!=arg || count >= (1 << (BUFFER_BITS-7))) result = 2;
            6: if (!running || disk_state!=2 || lba!=arg) result = 2;
            7: if (!running || (disk_state!=2 && disk_state!=3) || lba!=arg) result = 2;
            8: finish = mem_idle;
            default: result = 4;
        endcase
    end

    always @(posedge clk) begin
        if (reset || stop) begin
            hold <= 1;
            cache_clean <= 0;
        end else if (command && op==4 && result==0) hold <= 0;
        else if (trapped && synced) cache_clean <= 1;
    end

    tang_memory #(.ADDR_BITS(ADDR_BITS)) path(
        clk,reset,running,mem_select,op,arg[15:0],count[16:0],mem_done,mem_idle,
        mem_rd,in_word,mem_put,mem_wr,mem_word,
        req && !stop,ready,addr,wr,beats,wvalid,wready,wdata,mask,rsp,rdata,last,error,
        sd_start,sd_write,line,sd_in,sd_done,sd_valid,sd_out);
    wire disk_accept = command && (op==5 || op==7) && result==0;
    wire disk_ready,disk_error;
`ifdef NANO_DVI
    wire display = dev_addr[31:3]==29'h10000002 && dev_addr[1:0]==0 && dev_mask==15;
    wire video_write = dev && display && video_ready;
    reg uploading;
    always @(posedge clk) begin
        if (reset || (mem_select && op!=1)) uploading <= 1;
        else if (command && op==4 && result==0) uploading <= 0;
    end
    assign dev_ready = display ? video_ready : disk_ready;
    assign dev_error = !display && disk_error;
    wire disk_request = dev && !display;
`else
    assign dev_ready = disk_ready;
    assign dev_error = disk_error;
    wire disk_request = dev;
`endif
    tang_disk disk(
        clk,hold,disk_request,dev_addr,dev_mask,dev_data,disk_ready,disk_error,
        disk_state,lba,disk_index,disk_put,disk_accept,count[2:0],disk_hits);
    wire bank;
    wire [15:0] events;
    r86_system cpu(
        .clock(clk),.reset(hold),
        .io_ram_req_ready(ready && !stop),.io_ram_req_valid(req),
        .io_ram_req_bits_address(addr),.io_ram_req_bits_write(wr),.io_ram_req_bits_beats(beats),
        .io_ram_w_ready(wready),.io_ram_w_valid(wvalid),.io_ram_w_bits_data(wdata),
        .io_ram_w_bits_strobes(mask),.io_ram_rsp_valid(rsp),.io_ram_rsp_bits_data(rdata),
        .io_ram_rsp_bits_last(last),.io_ram_rsp_bits_error(error),
        .io_dev_valid(dev),.io_dev_addr(dev_addr),.io_dev_wdata(dev_data),
        .io_dev_wstrb(dev_mask),.io_dev_ready(dev_ready),.io_dev_rdata(in_word),
        .io_dev_error(dev_error),.io_sync(trapped),.io_synced(synced),.io_trap(trapped),
        .io_trap_pc(trap_pc),.io_trap_cause(cause),.io_trap_value(trap_value),
        .io_retire_valid(retire),.io_retire_pc(pc),.io_retire_word(word),
        .io_retire_bank(bank),.io_retire_write(),.io_retire_rd(),.io_retire_value(),.io_events(events));

    reg [63:0] cycles,retired;
    reg [31:0] last_pc,last_word,fills,backs,io_words;
    always @(posedge clk) begin
        if (hold) begin
            cycles<=0;
            retired<=0;
            last_pc<=0;
            last_word<=0;
            fills<=0;
            backs<=0;
            io_words<=0;
        end else if (!trapped) begin
            cycles<=cycles+1'b1;
            if (retire) begin
                retired<=retired+1'b1;
                last_pc<=pc;
                last_word<=word;
            end
            if (req && ready && !wr) fills<=fills+1'b1;
            if (req && ready && wr) backs<=backs+1'b1;
            if (disk_request && disk_ready) io_words<=io_words+1'b1;
        end
    end
    // The second status page counts clocks, including only actual stalls
    // for synchronous disk service. Different events can overlap.
    reg [63:0] perf [0:7];
    reg [7:0] sample;
    integer i;
    always @(posedge clk) begin
        sample <= hold || trapped ? 0 :
            {events[8],events[15],events[4],events[5],events[0],
             retire && bank,!mem_idle,disk_request && !disk_ready};
        for (i=0; i<8; i=i+1) begin
            if (hold) perf[i] <= 0;
            else if (sample[i]) perf[i] <= perf[i]+1'b1;
        end
    end
    wire [31:0] flags = {13'b0,disk_hits,cause,1'b0,disk_state,4'b0,drained,trapped,hold,sd_ready};
    localparam [31:0] HZ = MHZ * 1000000;
    assign status =
`ifdef NANO_DVI
        count==4 ? video_status :
`endif
        count==2 ? {perf[7],perf[6],perf[5],perf[4],perf[3],perf[2],perf[1],perf[0]} :
        {32'd2,HZ,io_words,backs,fills,last_word,last_pc,
         retired,cycles,trap_value,trap_pc,lba,flags,SIGNATURE};
