// In-memory routing regressions. No DLL, driver, socket or live packet is used.
#define main argus_worker_entry
#include "main.cpp"
#undef main
#include <cassert>

namespace {
struct Example {
    WINDIVERT_IPHDR ip{};
    WINDIVERT_IPV6HDR ip6{};
    WINDIVERT_TCPHDR tcp{};
    WINDIVERT_UDPHDR udp{};
    bool six{}, stream{};
};

BOOL parseFake(const VOID* data,UINT len,PWINDIVERT_IPHDR* v4,PWINDIVERT_IPV6HDR* v6,
               UINT8*,PWINDIVERT_ICMPHDR*,PWINDIVERT_ICMPV6HDR*,PWINDIVERT_TCPHDR* tcp,
               PWINDIVERT_UDPHDR* udp,PVOID*,UINT*,PVOID*,UINT*) {
    if(len!=sizeof(Example))return FALSE;
    auto& p=*static_cast<Example*>(const_cast<void*>(data));
    if(p.six)*v6=&p.ip6;else *v4=&p.ip;
    if(p.stream)*tcp=&p.tcp;else *udp=&p.udp;
    return TRUE;
}
int recalculated=0;
BOOL markChecksum(VOID*,UINT,WINDIVERT_ADDRESS*,UINT64){++recalculated;return TRUE;}

void exercise(bool six,bool stream,bool dns){
    const ULONG pid=99001;
    const USHORT port=htons(45510),remote=htons(dns?53:443);
    IP local{192,0,2,8},peer{198,51,100,9},newIp{203,0,113,1},resolver{203,0,113,2};
    if(six){
        local={0x20,1,0xd,0xb8,1};peer={0x20,1,0xd,0xb8,2};
        newIp={0x20,1,0xd,0xb8,3};resolver={0x20,1,0xd,0xb8,4};
    }
    Rules rules{{L"C:\\Apps\\example.exe","{ABC}",0,0,false,false,false}};
    Engine engine{{rules}};
    auto& card=engine.cards["{ABC}"];
    card.ip[six]=newIp;card.dns[six]=resolver;card.index[six]=42;
    auto& table=engine.tables[stream][six];
    table.data.resize(4096);
    if(stream && six){
        auto& t=*reinterpret_cast<MIB_TCP6TABLE_OWNER_PID*>(table.data.data());
        t.dwNumEntries=1;auto& r=t.table[0];r.dwOwningPid=pid;r.dwLocalPort=port;r.dwRemotePort=remote;
        memcpy(r.ucLocalAddr,local.data(),16);memcpy(r.ucRemoteAddr,peer.data(),16);
    }else if(stream){
        auto& t=*reinterpret_cast<MIB_TCPTABLE_OWNER_PID*>(table.data.data());
        t.dwNumEntries=1;auto& r=t.table[0];r.dwOwningPid=pid;r.dwLocalPort=port;r.dwRemotePort=remote;
        memcpy(&r.dwLocalAddr,local.data(),4);memcpy(&r.dwRemoteAddr,peer.data(),4);
    }else if(six){
        auto& t=*reinterpret_cast<MIB_UDP6TABLE_OWNER_PID*>(table.data.data());
        t.dwNumEntries=1;t.table[0].dwOwningPid=pid;t.table[0].dwLocalPort=port;
    }else{
        auto& t=*reinterpret_cast<MIB_UDPTABLE_OWNER_PID*>(table.data.data());
        t.dwNumEntries=1;t.table[0].dwOwningPid=pid;t.table[0].dwLocalPort=port;
    }
    Api api;api.parse=parseFake;api.checksums=markChecksum;
    Example p{};p.six=six;p.stream=stream;
    void* src=six?(void*)p.ip6.SrcAddr:(void*)&p.ip.SrcAddr;
    void* dst=six?(void*)p.ip6.DstAddr:(void*)&p.ip.DstAddr;
    size_t n=six?16:4;
    memcpy(src,local.data(),n);memcpy(dst,peer.data(),n);
    p.tcp.Syn=1;p.tcp.SrcPort=p.udp.SrcPort=port;p.tcp.DstPort=p.udp.DstPort=remote;
    WINDIVERT_ADDRESS meta{};meta.Outbound=1;meta.Network.IfIdx=7;
    engine.owners.cache[pid]=&rules[0];
    engine.owners.refreshed=table.stamp=engine.lastCards=GetTickCount64();
    auto count=recalculated;
    assert(engine.process(api,&p,sizeof(p),meta));
    assert(address(src,six)==newIp && address(dst,six)==(dns?resolver:peer));
    assert(meta.Network.IfIdx==42 && engine.inverse.size()==1 && recalculated==count+1);
    std::swap(p.tcp.SrcPort,p.tcp.DstPort);std::swap(p.udp.SrcPort,p.udp.DstPort);
    memcpy(src,(dns?resolver:peer).data(),n);memcpy(dst,newIp.data(),n);meta.Outbound=0;
    assert(engine.process(api,&p,sizeof(p),meta));
    assert(address(src,six)==peer && address(dst,six)==local);
    assert(meta.Network.IfIdx==7 && recalculated==count+2);
    engine.prune(GetTickCount64()+3600001);
    assert(engine.flows.empty() && engine.inverse.empty());
}
}
int main(){
    if(auto code=selftest())return code;
    for(bool six:{false,true})for(bool tcp:{false,true})for(bool dns:{false,true})exercise(six,tcp,dns);
    std::cout<<"PASS: 8 IPv4/IPv6, TCP/UDP, direct/DNS request-reply and expiry cases\n";
    return 0;
}
