// ArgusPro optional application routing worker. Windows x64, WinDivert 2.2.2.
// The only control channel is an inherited pipe. Never execute a policy path.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <iphlpapi.h>
#include <tlhelp32.h>
#include <fcntl.h>
#include <io.h>
#include <windivert.h>
#include <algorithm>
#include <array>
#include <atomic>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <map>
#include <sstream>
#include <string>
#include <thread>
#include <vector>
#pragma comment(lib,"iphlpapi.lib")
#pragma comment(lib,"ws2_32.lib")
#pragma comment(lib,"advapi32.lib")

namespace {
using IP = std::array<unsigned char,16>;
using Tick = ULONGLONG;
struct Rule {
    std::wstring exe;
    std::string adapter;
    int proto, family;
    bool systemDns, fallback, children;
    bool accepts(bool tcp,bool v6) const {
        return (!proto || proto==(tcp?1:2)) && (!family || family==(v6?2:1));
    }
};
using Rules=std::vector<Rule>;
bool readRules(std::istream& in,Rules& rules) {
    std::string line;
    if(!std::getline(in,line)||line!="ARGUS-ROUTES/1")return false;
    while(std::getline(in,line)){
        if(line=="END")return !rules.empty();
        if(rules.size()>=4096 || line.size()<15 || line.size()>33000 || line[5]!='\t' ||
           line.find_first_not_of("012")<2 || line.find_first_not_of("01",2)!=5)return false;
        auto end=line.find('\t',6);
        if(end==std::string::npos || end==6 || end>134)return false;
        auto guid=line.substr(6,end-6);
        if(guid.find_first_not_of("0123456789ABCDEFabcdef{}-")!=std::string::npos)return false;
        auto path=line.substr(end+1);
        if(path.size()<8 || path.substr(1,2)!=":\\" || path.find_first_of("\t\r\n")!=std::string::npos ||
            path.find('\0')!=std::string::npos || _stricmp(path.c_str()+path.size()-4,".exe")!=0)return false;
        std::wstring w(path.size(),0);
        auto n=MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,path.data(),int(path.size()),w.data(),int(w.size()));
        if(!n)return false;
        w.resize(n);
        rules.push_back({w,guid,line[0]-'0',line[1]-'0',line[2]=='1',line[3]=='1',line[4]=='1'});
    }
    return false;
}
IP address(const void* src,bool v6){
    IP a{};memcpy(a.data(),src,v6?16:4);return a;
}
bool unicast(const IP& ip,bool v6) {
    if(v6)return ip!=IP{} && ip[0]!=0xff && !(ip[0]==0xfe && (ip[1]&0xc0)==0x80);
    return ip[0] && ip[0]!=127 && ip[0]<224 && !(ip[0]==169 && ip[1]==254);
}
struct Adapter { IP ip[2]{},dns[2]{};DWORD index[2]{}; };
using Adapters=std::map<std::string,Adapter>;
Adapters adapters(){
    ULONG n=16384;
    std::vector<BYTE> data;
    for(int i=0;i<3 && n<=16*1024*1024;i++){
        data.resize(n);
        auto a=reinterpret_cast<IP_ADAPTER_ADDRESSES*>(data.data());
        ULONG ret=GetAdaptersAddresses(AF_UNSPEC,GAA_FLAG_SKIP_ANYCAST|GAA_FLAG_SKIP_MULTICAST,nullptr,a,&n);
        if(ret==ERROR_BUFFER_OVERFLOW)continue;
        if(ret!=NO_ERROR)break;
        Adapters out;
        for(;a;a=a->Next){
            if(a->OperStatus!=IfOperStatusUp || a->IfType==IF_TYPE_SOFTWARE_LOOPBACK || !a->AdapterName)continue;
            std::string id=a->AdapterName;
            for(auto& c:id)if(c>='a' && c<='f')c-=32;
            auto& item=out[id];
            item.index[0]=a->IfIndex;item.index[1]=a->Ipv6IfIndex;
            auto add=[](IP* slots,SOCKADDR* sa){
                if(!sa || (sa->sa_family!=AF_INET && sa->sa_family!=AF_INET6))return;
                bool six=sa->sa_family==AF_INET6;
                IP candidate=six?address(&reinterpret_cast<sockaddr_in6*>(sa)->sin6_addr,true)
                                :address(&reinterpret_cast<sockaddr_in*>(sa)->sin_addr,false);
                if(slots[six]==IP{} && unicast(candidate,six))slots[six]=candidate;
            };
            for(auto p=a->FirstUnicastAddress;p;p=p->Next)
                if(p->DadState==IpDadStatePreferred)add(item.ip,p->Address.lpSockaddr);
            for(auto p=a->FirstDnsServerAddress;p;p=p->Next)add(item.dns,p->Address.lpSockaddr);
        }
        return out;
    }
    return {};
}
// Process ownership is looked up only for new connections. A reused parent PID
// must have a creation time no later than the child.
struct Process { std::wstring path; ULONGLONG born=0; };
Process image(DWORD pid){
    Process p;
    HANDLE h=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,FALSE,pid);
    if(!h)return p;
    FILETIME c{},e{},k{},u{};
    DWORD n=32768;
    std::wstring path(n,0);
    if(QueryFullProcessImageNameW(h,0,path.data(),&n)&&GetProcessTimes(h,&c,&e,&k,&u)){
        path.resize(n);p.path=std::move(path);memcpy(&p.born,&c,sizeof(c));
    }
    CloseHandle(h);return p;
}
struct Owners{
    // The policy is immutable for this worker's lifetime. Keep pointers, not a
    // second copy of all paths, and use Windows ordinal case-insensitive ordering.
    std::vector<const Rule*> index;
    bool inherit=false;
    Owners(const Rules& rules){
        index.reserve(rules.size());
        for(const auto& r:rules){index.push_back(&r);inherit|=r.children;}
        std::sort(index.begin(),index.end(),[](auto a,auto b){return compare(a->exe,b->exe)==CSTR_LESS_THAN;});
    }
    static int compare(const std::wstring& a,const std::wstring& b){
        return CompareStringOrdinal(a.c_str(),-1,b.c_str(),-1,TRUE);
    }
    const Rule* exact(const std::wstring& path)const{
        auto it=std::lower_bound(index.begin(),index.end(),path,[](auto r,const auto& p){
            return compare(r->exe,p)==CSTR_LESS_THAN;
        });
        return it!=index.end()&&compare((*it)->exe,path)==CSTR_EQUAL?*it:nullptr;
    }
    Tick refreshed=0;
    std::map<DWORD,DWORD> parents;
    std::map<DWORD,const Rule*> cache;
    const Rule* find(DWORD pid,Tick now){
        if(!pid)return nullptr;
        if(!refreshed||now-refreshed>750){
            refreshed=now;cache.clear();parents.clear();
            if(inherit){
                HANDLE h=CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS,0);
                PROCESSENTRY32W e{};e.dwSize=sizeof(e);
                if(h!=INVALID_HANDLE_VALUE){
                    if(Process32FirstW(h,&e))do{parents[e.th32ProcessID]=e.th32ParentProcessID;}while(Process32NextW(h,&e));
                    CloseHandle(h);
                }
            }
        }
        if(auto it=cache.find(pid);it!=cache.end())return it->second;
        DWORD current=pid;ULONGLONG last=~0ULL;
        for(int depth=0;depth<16 && current>4;depth++){
            auto p=image(current);if(!p.born || p.born>last)break;
            last=p.born;
            if(auto r=exact(p.path))return cache[pid]=(depth==0||r->children)?r:nullptr;
            auto parent=parents.find(current);if(parent==parents.end()||parent->second==current)break;
            current=parent->second;
        }
        return cache[pid]=nullptr;
    }
};
// The same key, oriented from local to peer, indexes both directions.
struct Key {
    IP local,peer;
    unsigned short port,remote;
    bool tcp,v6;
    auto operator<=>(const Key&)const=default;
};
struct Table{
    std::vector<BYTE> data;
    Tick stamp=0;
    bool read(bool tcp,bool v6,Tick now){
        DWORD size=DWORD(data.size());
        for(int pass=0;pass<3;pass++){
            auto family=v6?AF_INET6:AF_INET;
            auto rc=tcp?GetExtendedTcpTable(data.data(),&size,FALSE,family,TCP_TABLE_OWNER_PID_ALL,0)
                       :GetExtendedUdpTable(data.data(),&size,FALSE,family,UDP_TABLE_OWNER_PID,0);
            if(rc==NO_ERROR){stamp=now;return true;}
            if(rc!=ERROR_INSUFFICIENT_BUFFER||size>64*1024*1024)break;
            data.resize(size+4096);
        }
        stamp=0;return false;
    }
    DWORD lookup(const Key& k){
        if(k.tcp){
            if(k.v6){
                auto t=reinterpret_cast<MIB_TCP6TABLE_OWNER_PID*>(data.data());
                for(DWORD i=0;i<t->dwNumEntries;i++){
                    auto& r=t->table[i];
                    if(r.dwLocalPort==k.port && r.dwRemotePort==k.remote && address(r.ucLocalAddr,true)==k.local &&
                       address(r.ucRemoteAddr,true)==k.peer)return r.dwOwningPid;
                }
            }else{
                auto t=reinterpret_cast<MIB_TCPTABLE_OWNER_PID*>(data.data());
                for(DWORD i=0;i<t->dwNumEntries;i++){
                    auto& r=t->table[i];
                    if(r.dwLocalPort==k.port && r.dwRemotePort==k.remote && address(&r.dwLocalAddr,false)==k.local &&
                       address(&r.dwRemoteAddr,false)==k.peer)return r.dwOwningPid;
                }
            }
            return 0;
        }
        DWORD exact=0,any=0;
        auto consider=[&](const IP& ip,DWORD pid){
            if(ip!=k.local && ip!=IP{})return;
            auto& target=ip==k.local?exact:any;
            target=target && target!=pid?MAXDWORD:pid;
        };
        if(k.v6){
            auto t=reinterpret_cast<MIB_UDP6TABLE_OWNER_PID*>(data.data());
            for(DWORD i=0;i<t->dwNumEntries;i++){
                auto& r=t->table[i];if(r.dwLocalPort==k.port)consider(address(r.ucLocalAddr,true),r.dwOwningPid);
            }
        }else{
            auto t=reinterpret_cast<MIB_UDPTABLE_OWNER_PID*>(data.data());
            for(DWORD i=0;i<t->dwNumEntries;i++){
                auto& r=t->table[i];if(r.dwLocalPort==k.port)consider(address(&r.dwLocalAddr,false),r.dwOwningPid);
            }
        }
        auto pid=exact?exact:any;return pid==MAXDWORD?0:pid;
    }
    DWORD owner(const Key& k,Tick now){
        if(stamp && now-stamp<100)if(auto pid=lookup(k))return pid;
        return read(k.tcp,k.v6,now)?lookup(k):0;
    }
};
enum class Action { pass, block, translate };
struct Decision { Action action=Action::pass;Key wire{};DWORD index=0; };
Decision route(const Key& key,const Rule* rule,const Adapters& cards){
    if(!rule || !rule->accepts(key.tcp,key.v6))return {};
    const bool dns=key.remote==htons(53);
    if(dns && rule->systemDns)return {};
    auto failed=Decision{rule->fallback?Action::pass:Action::block};
    auto it=cards.find(rule->adapter);
    if(it==cards.end())return failed;
    auto& net=it->second;
    if(!net.index[key.v6] || net.ip[key.v6]==IP{})return failed;
    auto out=key;out.local=net.ip[key.v6];
    if(dns){
        if(net.dns[key.v6]==IP{})return failed;
        out.peer=net.dns[key.v6];
    }
    if(out==key)return {};
    return {Action::translate,out,net.index[key.v6]};
}
struct Api{
    decltype(&WinDivertOpen) open{};
    decltype(&WinDivertRecv) recv{};
    decltype(&WinDivertSend) send{};
    decltype(&WinDivertClose) close{};
    decltype(&WinDivertShutdown) shutdown{};
    decltype(&WinDivertHelperParsePacket) parse{};
    decltype(&WinDivertHelperCalcChecksums) checksums{};
    bool load(){
        wchar_t path[32768]{};
        DWORD n=GetModuleFileNameW(nullptr,path,32768);
        if(!n||n>=32768)return false;
        std::wstring dll(path);dll.resize(dll.find_last_of(L"\\")+1);dll+=L"WinDivert.dll";
        auto h=LoadLibraryExW(dll.c_str(),nullptr,LOAD_LIBRARY_SEARCH_SYSTEM32|LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR);
        if(!h)return false;
#define RESOLVE(name,fn) name=reinterpret_cast<decltype(name)>(GetProcAddress(h,#fn)); if(!name)return false
        RESOLVE(open,WinDivertOpen);RESOLVE(recv,WinDivertRecv);RESOLVE(send,WinDivertSend);
        RESOLVE(shutdown,WinDivertShutdown);RESOLVE(close,WinDivertClose);
        RESOLVE(parse,WinDivertHelperParsePacket);RESOLVE(checksums,WinDivertHelperCalcChecksums);
#undef RESOLVE
        return true;
    }
};
struct Flow { Decision decision;Tick last; const Rule* rule; DWORD original; Tick checked; };
struct Engine{
    Owners owners;
    Table tables[2][2];
    Adapters cards;
    Tick lastCards=0,pruned=0;
    std::map<Key,Flow> flows;
    std::map<Key,Key> inverse;
    void remove(std::map<Key,Flow>::iterator i){
        if(i->second.decision.action==Action::translate)inverse.erase(i->second.decision.wire);
        flows.erase(i);
    }
    void prune(Tick now){
        if(now-pruned<5000)return;
        pruned=now;
        for(auto it=flows.begin();it!=flows.end();){
            auto prev=it++;auto& f=prev->second;
            Tick age=prev->first.tcp?3600000:30000;
            if(now-f.last>age)remove(prev);
        }
    }
    bool process(Api& api,void* packet,UINT bytes,WINDIVERT_ADDRESS& a){
        PWINDIVERT_IPHDR ip=nullptr;PWINDIVERT_IPV6HDR ip6=nullptr;
        PWINDIVERT_TCPHDR tcp=nullptr;PWINDIVERT_UDPHDR udp=nullptr;
        if(!api.parse(packet,bytes,&ip,&ip6,nullptr,nullptr,nullptr,&tcp,&udp,nullptr,nullptr,nullptr,nullptr) ||
            (!tcp&&!udp)||(!ip&&!ip6))return true;
        void* src=ip?static_cast<void*>(&ip->SrcAddr):static_cast<void*>(ip6->SrcAddr);
        void* dst=ip?static_cast<void*>(&ip->DstAddr):static_cast<void*>(ip6->DstAddr);
        auto local=tcp?tcp->SrcPort:udp->SrcPort;
        auto remote=tcp?tcp->DstPort:udp->DstPort;
        if(!a.Outbound){std::swap(src,dst);std::swap(local,remote);}
        Key key{address(src,!!ip6),address(dst,!!ip6),local,remote,!!tcp,!!ip6};
        if(!unicast(key.peer,key.v6))return true;
        auto now=GetTickCount64();
        prune(now);
        Key converted{};
        if(!a.Outbound){
            if(inverse.empty())return true;
            auto rev=inverse.find(key);
            if(rev==inverse.end())return true;
            converted=rev->second;
            auto it=flows.find(converted);
            if(it==flows.end())return true;
            it->second.last=now;a.Network.IfIdx=it->second.original;
            if(tcp&&tcp->Rst)remove(it);
        }else{
            auto it=flows.find(key);
            const bool syn=tcp && tcp->Syn && !tcp->Ack;
            if(it!=flows.end() && (syn || (!tcp && now-it->second.last>2000))){
                remove(it);it=flows.end();
            }
            if(it==flows.end()){
                // Leave connections established before activation untouched.
                if(tcp&&!syn)return true;
                auto pid=tables[!!tcp][!!ip6].owner(key,now);
                auto rule=owners.find(pid,now);
                if(!rule && tcp)return true;
                if(!rule && !pid)return true;
                if(rule && (!lastCards || now-lastCards>=1000)){cards=adapters();lastCards=now;}
                auto d=route(key,rule,cards);
                if(d.action==Action::translate && inverse.contains(d.wire))return false;
                if(flows.size()>=65536)return !rule || rule->fallback;
                if(d.action==Action::translate)inverse.emplace(d.wire,key);
                it=flows.emplace(key,Flow{d,now,rule,a.Network.IfIdx,lastCards}).first;
            }
            auto& f=it->second;
            auto& d=f.decision;
            if(f.rule && now-lastCards>=1000){
                lastCards=now;cards=adapters();
            }
            if(f.rule && f.checked!=lastCards){
                f.checked=lastCards;
                auto next=route(key,f.rule,cards);
                if(next.action!=d.action || next.wire!=d.wire || next.index!=d.index){
                    if(tcp){if(d.action==Action::translate)inverse.erase(d.wire);d=Decision{f.rule->fallback?Action::pass:Action::block};}
                    else {remove(it);return next.action==Action::pass;}
                }
            }
            f.last=now;
            if(d.action==Action::block)return false;
            if(d.action==Action::pass)return true;
            converted=d.wire;a.Network.IfIdx=d.index;a.Network.SubIfIdx=0;
            if(tcp&&tcp->Rst)remove(it);
        }
        memcpy(src,converted.local.data(),key.v6?16:4);
        memcpy(dst,converted.peer.data(),key.v6?16:4);
        return !!api.checksums(packet,bytes,&a,0);
    }
};

int selftest(){
    // Entirely synthetic; never load the DLL or open a diversion handle.
    std::ostringstream many;
    many<<"ARGUS-ROUTES/1\n";
    for(int i=0;i<4096;i++)many<<"00000\t{AE}\tC:\\Apps\\"<<i<<"\\run.exe\n";
    std::istringstream stream(many.str()+"END\n");
    Rules batch;
    if(!readRules(stream,batch)||batch.size()!=4096)return 14;
    Owners lookup(batch);
    if(lookup.inherit||lookup.exact(L"c:\\apps\\3000\\RUN.exe")!=&batch[3000]||
       lookup.exact(L"C:\\Apps\\run.exe"))return 15;
    Rules rules;
    std::istringstream input("ARGUS-ROUTES/1\n00001\t{AE}\tC:\\A\\app.exe\nEND\n");
    if(!readRules(input,rules) || !rules[0].children)return 1;
    auto& rule=rules[0];Adapters cards;
    Key k{{192,0,2,8},{198,51,100,5},htons(40001),htons(443),true,false};
    if(route(k,&rule,cards).action!=Action::block)return 2;
    rule.fallback=true;
    if(route(k,&rule,cards).action!=Action::pass)return 3;
    rule.fallback=false;
    auto& a=cards[rule.adapter];a.ip[0]={192,0,2,4};a.index[0]=8;
    auto d=route(k,&rule,cards);
    if(d.action!=Action::translate||d.wire.local!=a.ip[0]||d.wire.peer!=k.peer||d.index!=8)return 4;
    if(route(k,nullptr,cards).action!=Action::pass)return 5;
    k.tcp=false;rule.proto=1;
    if(route(k,&rule,cards).action!=Action::pass)return 6;
    rule.proto=2;k.remote=htons(53);
    if(route(k,&rule,cards).action!=Action::block)return 7;
    a.dns[0]={192,0,2,1};
    if(route(k,&rule,cards).wire.peer!=a.dns[0])return 8;
    rule.systemDns=true;if(route(k,&rule,cards).action!=Action::pass)return 9;
    k.remote=htons(443);k.v6=true;
    if(route(k,&rule,cards).action!=Action::block)return 10;
    a.ip[1]={0x20,1,0xd,0xb8,1};a.index[1]=22;
    if(route(k,&rule,cards).wire.local!=a.ip[1])return 11;
    rule.family=1;if(route(k,&rule,cards).action!=Action::pass)return 12;
    std::istringstream bad("ARGUS-ROUTES/1\n99999\tA\tC:\\A\\app.exe\nEND\n");
    return readRules(bad,rules)?13:0;
}
}
int main(int argc,char** argv){
    if(argc!=2)return 64;
    if(!strcmp(argv[1],"--self-test"))return selftest();
    if(strcmp(argv[1],"--stdio"))return 64;
    _setmode(_fileno(stdout),_O_BINARY);
    _setmode(_fileno(stdin),_O_BINARY);
    Rules rules;
    if(!readRules(std::cin,rules))return 65;
    Api api;
    if(!api.load())return 66;
    bool tcp=false,udp=false;
    for(auto& r:rules){tcp|=r.proto!=2;udp|=r.proto!=1;}
    std::string filter="!loopback and !impostor and ";
    filter+=(tcp&&udp)?"(tcp or udp)":tcp?"tcp":"udp";
    HANDLE h=api.open(filter.c_str(),WINDIVERT_LAYER_NETWORK,0,0);
    if(h==INVALID_HANDLE_VALUE)return 67;
    std::atomic_bool done=false;
    std::thread worker([&]{
        Engine engine{{rules}};
        std::vector<BYTE> packet(65575);
        WINDIVERT_ADDRESS meta{};
        UINT length=0;
        while(api.recv(h,packet.data(),UINT(packet.size()),&length,&meta)){
            if(engine.process(api,packet.data(),length,meta)){
                UINT written=0;
                if(!api.send(h,packet.data(),length,&written,&meta) && GetLastError()==ERROR_INVALID_HANDLE)break;
            }
        }
        if(!done)ExitProcess(68);
    });
    std::cout<<"OK\n"<<std::flush;
    std::cin.get();
    done=true;
    api.shutdown(h,WINDIVERT_SHUTDOWN_RECV);
    worker.join();api.close(h);
    return 0;
}
